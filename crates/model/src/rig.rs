//! The CPU half of a model: one fixed-point skeleton over the whole node
//! hierarchy, the scene's clips retargeted onto it, and the skins.

use renew_anim::{Affine3, Clip, ClipBuilder, Interpolation, Skeleton, SkeletonBuilder};
use renew_fixed::Fixed;
use renew_math::Mat4;
use renew_mesh::scene::{self, Property, Scene};

use crate::ModelError;

/// Marks a node that has no joint (only a node the hierarchy walk cannot
/// reach, which a validated scene does not have).
const NO_JOINT: u32 = u32::MAX;

/// A skin as the instance evaluates it: where its palette sits in the
/// instance's palette buffer, its joint nodes and their inverse binds.
#[derive(Clone, Debug)]
pub(crate) struct SkinBinding {
    /// Offset of the skin's first matrix in the instance palette buffer.
    pub(crate) first: usize,
    /// The node of each joint, in [`scene::Skin::joints`] order.
    pub(crate) nodes: Vec<u32>,
    /// One inverse bind matrix per joint (identity where the file gave none).
    pub(crate) inverse_bind: Vec<Mat4>,
}

/// A node, reachable from the scene's roots, that carries a mesh.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MeshNode {
    /// The node.
    pub(crate) node: u32,
    /// The scene mesh it carries.
    pub(crate) mesh: u32,
    /// The skin deforming it, when the node names one and the mesh has
    /// joint weights.
    pub(crate) skin: Option<usize>,
}

/// The animation side of a model, with no GPU resources: a skeleton with
/// one joint per scene node, the scene's clips over that skeleton, and the
/// scene's skins. Build it once per scene and share it.
///
/// Every node becomes a joint, in parents-first order, so a glTF track
/// maps onto exactly one joint and rigid meshes, skins and attachments all
/// read the same model pose. Joint names are `"{node}:{name}"` (the node
/// index, a colon, the node's name or nothing), which keeps them unique.
/// The skeleton's own inverse binds are identity: skinning uses the file's
/// inverse binds, kept per skin in `f32`.
#[derive(Clone, Debug)]
pub struct Rig {
    skeleton: Skeleton,
    clips: Vec<Clip>,
    joint_of_node: Vec<u32>,
    node_of_joint: Vec<u32>,
    skins: Vec<SkinBinding>,
    palette_len: usize,
    mesh_nodes: Vec<MeshNode>,
}

impl Rig {
    /// Builds the skeleton, clips and skins of a scene, with one line of
    /// text per thing skipped or approximated.
    ///
    /// A track that cannot be used (a morph weight track, a channel named
    /// twice, keys that do not fit) is dropped with a note; it never fails
    /// the whole rig. Clips keep the scene's order; a clip without a name
    /// is called `"clip {index}"`.
    ///
    /// # Errors
    ///
    /// [`ModelError::Scene`] when the scene fails
    /// [`Scene::validate`]; [`ModelError::Anim`] when it has more nodes
    /// than one skeleton holds.
    pub fn from_scene(scene: &Scene) -> Result<(Self, Vec<String>), ModelError> {
        scene.validate()?;
        let mut notes = Vec::new();

        let order = scene.parents_first();
        let mut joint_of_node = vec![NO_JOINT; scene.nodes.len()];
        let mut node_of_joint = Vec::with_capacity(order.len());
        let mut builder = SkeletonBuilder::new();
        for &node_index in &order {
            let Some(node) = scene.nodes.get(node_index as usize) else {
                continue;
            };
            let parent = node
                .parent
                .and_then(|parent| joint_of_node.get(parent as usize).copied())
                .filter(|&joint| joint != NO_JOINT)
                .map(|joint| joint as usize);
            let name = format!("{node_index}:{}", node.name.as_deref().unwrap_or(""));
            let joint =
                builder.joint_f32(&name, parent, node.translation, node.rotation, node.scale)?;
            builder.inverse_bind(joint, Affine3::IDENTITY)?;
            if let Some(slot) = joint_of_node.get_mut(node_index as usize) {
                *slot = u32::try_from(joint).unwrap_or(NO_JOINT);
            }
            node_of_joint.push(node_index);
        }
        if node_of_joint.len() != scene.nodes.len() {
            notes.push(format!(
                "{} node(s) are not reachable through the hierarchy and do not move",
                scene.nodes.len() - node_of_joint.len()
            ));
        }
        let skeleton = builder.build()?;

        let mut clips = Vec::with_capacity(scene.clips.len());
        for (index, source) in scene.clips.iter().enumerate() {
            clips.push(convert_clip(
                index,
                source,
                &joint_of_node,
                skeleton.joint_count(),
                &mut notes,
            )?);
        }

        let mut skins = Vec::with_capacity(scene.skins.len());
        let mut palette_len = 0;
        for skin in &scene.skins {
            let inverse_bind = (0..skin.joints.len())
                .map(|slot| {
                    skin.inverse_bind
                        .get(slot)
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                })
                .collect();
            skins.push(SkinBinding {
                first: palette_len,
                nodes: skin.joints.clone(),
                inverse_bind,
            });
            palette_len += skin.joints.len();
        }

        let mesh_nodes = reachable_mesh_nodes(scene, &mut notes);

        Ok((
            Self {
                skeleton,
                clips,
                joint_of_node,
                node_of_joint,
                skins,
                palette_len,
                mesh_nodes,
            },
            notes,
        ))
    }

    /// The skeleton: one joint per scene node, parents first, rest pose
    /// as the file placed the nodes.
    #[must_use]
    pub fn skeleton(&self) -> &Skeleton {
        &self.skeleton
    }

    /// The clips, in the same order as the scene's clips.
    #[must_use]
    pub fn clips(&self) -> &[Clip] {
        &self.clips
    }

    /// The index of the first clip with this name.
    #[must_use]
    pub fn find_clip(&self, name: &str) -> Option<usize> {
        self.clips.iter().position(|clip| clip.name() == name)
    }

    /// A clip's length in seconds; zero for an index out of range.
    #[must_use]
    pub fn clip_duration(&self, clip: usize) -> f32 {
        self.clips
            .get(clip)
            .map_or(0.0, |clip| clip.duration().to_f32())
    }

    /// The skeleton joint that stands for a scene node.
    #[must_use]
    pub fn joint_of_node(&self, node: u32) -> Option<usize> {
        self.joint_of_node
            .get(node as usize)
            .copied()
            .filter(|&joint| joint != NO_JOINT)
            .map(|joint| joint as usize)
    }

    /// The scene node a skeleton joint stands for.
    #[must_use]
    pub fn node_of_joint(&self, joint: usize) -> Option<u32> {
        self.node_of_joint.get(joint).copied()
    }

    /// How many nodes the scene has (node matrices an instance keeps).
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.joint_of_node.len()
    }

    /// How many skins the scene has.
    #[must_use]
    pub fn skin_count(&self) -> usize {
        self.skins.len()
    }

    /// How many joints a skin has (the length of its palette); zero for a
    /// skin out of range.
    #[must_use]
    pub fn skin_joint_count(&self, skin: usize) -> usize {
        self.skins.get(skin).map_or(0, |skin| skin.nodes.len())
    }

    pub(crate) fn skins(&self) -> &[SkinBinding] {
        &self.skins
    }

    pub(crate) fn node_of_joint_table(&self) -> &[u32] {
        &self.node_of_joint
    }

    pub(crate) fn palette_len(&self) -> usize {
        self.palette_len
    }

    pub(crate) fn mesh_nodes(&self) -> &[MeshNode] {
        &self.mesh_nodes
    }
}

/// The node property a converted track drives.
#[derive(Clone, Copy, Debug)]
enum Channel {
    Translation,
    Rotation,
    Scale,
}

/// One scene clip as a fixed-point clip over the node skeleton.
fn convert_clip(
    index: usize,
    source: &scene::Clip,
    joint_of_node: &[u32],
    joint_count: usize,
    notes: &mut Vec<String>,
) -> Result<Clip, ModelError> {
    let name = source
        .name
        .clone()
        .unwrap_or_else(|| format!("clip {index}"));
    let mut builder = ClipBuilder::new(&name, joint_count);
    let mut weights_skipped = 0_usize;
    let mut keys_merged = 0_usize;
    for track in &source.tracks {
        let property = match track.property {
            Property::Translation => Channel::Translation,
            Property::Rotation => Channel::Rotation,
            Property::Scale => Channel::Scale,
            Property::Weights => {
                weights_skipped += 1;
                continue;
            }
        };
        let Some(joint) = joint_of_node
            .get(track.node as usize)
            .copied()
            .filter(|&joint| joint != NO_JOINT)
        else {
            notes.push(format!(
                "clip \"{name}\": a {property:?} track on node {} names no joint; dropped",
                track.node
            ));
            continue;
        };
        let joint = joint as usize;
        let interpolation = match track.interpolation {
            scene::Interpolation::Step => Interpolation::Step,
            scene::Interpolation::Linear => Interpolation::Linear,
            scene::Interpolation::CubicSpline => Interpolation::CubicSpline,
        };
        keys_merged += collapsed_keys(&track.times);
        // The `_f32` builders convert through `Fixed` and drop every key
        // whose converted time does not advance, with its values.
        let added = match property {
            Channel::Translation => {
                builder.translation_f32(joint, interpolation, &track.times, &track.values)
            }
            Channel::Rotation => {
                builder.rotation_f32(joint, interpolation, &track.times, &track.values)
            }
            Channel::Scale => builder.scale_f32(joint, interpolation, &track.times, &track.values),
        }
        .map(|_| ());
        if let Err(error) = added {
            notes.push(format!(
                "clip \"{name}\": the {property:?} track on node {} was dropped: {error}",
                track.node
            ));
        }
    }
    if weights_skipped > 0 {
        notes.push(format!(
            "clip \"{name}\": {weights_skipped} morph weight track(s) skipped (morph targets are not animated)"
        ));
    }
    if keys_merged > 0 {
        notes.push(format!(
            "clip \"{name}\": {keys_merged} key(s) less than 1/65536 s after the one before were dropped"
        ));
    }
    if source.duration.is_finite() && source.duration > 0.0 {
        builder.duration(Fixed::from_f32(source.duration));
    }
    Ok(builder.build()?)
}

/// How many keys of a time list the fixed-point conversion collapses onto
/// the key before them (what the clip builder drops).
fn collapsed_keys(times: &[f32]) -> usize {
    let mut keys = times.iter().map(|&time| Fixed::from_f32(time));
    let Some(first) = keys.next() else {
        return 0;
    };
    let mut last = first.max(Fixed::ZERO);
    let mut collapsed = 0;
    for time in keys {
        if time > last {
            last = time;
        } else {
            collapsed += 1;
        }
    }
    collapsed
}

/// Every node reachable from the scene's roots that carries a mesh, in
/// depth-first order from the roots.
fn reachable_mesh_nodes(scene: &Scene, notes: &mut Vec<String>) -> Vec<MeshNode> {
    let mut found = Vec::new();
    let mut seen = vec![false; scene.nodes.len()];
    let mut stack: Vec<u32> = scene.roots.iter().rev().copied().collect();
    while let Some(index) = stack.pop() {
        let Some(node) = scene.nodes.get(index as usize) else {
            continue;
        };
        match seen.get_mut(index as usize) {
            Some(seen) if !*seen => *seen = true,
            _ => continue,
        }
        if let Some(mesh) = node.mesh
            && let Some(data) = scene.meshes.get(mesh as usize)
        {
            let skin = node
                .skin
                .map(|skin| skin as usize)
                .filter(|&skin| skin < scene.skins.len());
            let skin = match (skin, data.is_skinned()) {
                (Some(skin), true) => Some(skin),
                (Some(_), false) => {
                    notes.push(format!(
                        "node {index}: names a skin but its mesh has no joint weights; drawn rigid"
                    ));
                    None
                }
                (None, true) => {
                    notes.push(format!(
                        "node {index}: its mesh has joint weights but the node names no skin; drawn in the bind pose"
                    ));
                    None
                }
                (None, false) => None,
            };
            found.push(MeshNode {
                node: index,
                mesh,
                skin,
            });
        }
        stack.extend(node.children.iter().rev());
    }
    found
}
