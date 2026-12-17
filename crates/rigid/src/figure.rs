//! Articulated figures: a tree of jointed bodies built from a description, with
//! orientation drives that follow target poses (physically driven characters, ragdolls).

use crate::body::BodyDesc;
use crate::collider::{ColliderDesc, Material};
use crate::handle::{BodyHandle, JointHandle};
use crate::joint::{AngularDrive, AxisMotion, JointDesc, JointKind, Limit, SixDof, Spring};
use crate::shape::Shape;
use crate::world::World;
use crate::{Filter, RigidError};
use renew_fixed::{Fixed, Quat, Transform3, Vec3};

/// One bone of a figure: a body, its shape, and the joint to its parent.
#[derive(Clone, Debug)]
pub struct BoneDesc {
    /// Index of an earlier bone this one hangs from; `None` for the root.
    pub parent: Option<usize>,
    /// Bind pose of the bone's body origin in figure space. The bone's local X axis is the
    /// twist axis of the joint to its parent; Y and Z are the swing axes.
    pub pose: Transform3,
    /// Collision shape.
    pub shape: Shape,
    /// Pose of the shape in the bone's frame.
    pub shape_local: Transform3,
    /// Mass in kilograms.
    pub mass: Fixed,
    /// Joint position in figure space (bind pose).
    pub joint_anchor: Vec3,
    /// Twist range about the joint-frame X axis, radians, relative to the bind pose.
    pub twist_limit: Limit,
    /// Swing ranges about the joint-frame Y and Z axes, radians, relative to the bind pose.
    pub swing_limit: [Limit; 2],
    /// Angular drive toward the target rotation: N·m/rad and N·m·s/rad.
    pub drive: Spring,
    /// Drive torque cap in N·m; zero is unlimited.
    pub max_force: Fixed,
    /// Surface properties of the bone's collider.
    pub material: Material,
    /// Collision layer and mask of the bone's collider.
    pub filter: Filter,
}

impl BoneDesc {
    /// A bone with the given parent, bind pose, shape and mass; joint at the bone origin,
    /// limits of ±0.5 rad, no drive, default material and filter.
    #[must_use]
    pub fn new(parent: Option<usize>, pose: Transform3, shape: Shape, mass: Fixed) -> Self {
        Self {
            parent,
            pose,
            shape,
            shape_local: Transform3::IDENTITY,
            mass,
            joint_anchor: pose.translation,
            twist_limit: Limit::symmetric(Fixed::HALF),
            swing_limit: [Limit::symmetric(Fixed::HALF); 2],
            drive: Spring::default(),
            max_force: Fixed::ZERO,
            material: Material::default(),
            filter: Filter::ALL,
        }
    }
}

/// A figure to build: bones in parent-before-child order.
#[derive(Clone, Debug, Default)]
pub struct FigureDesc {
    /// The bones; a bone's parent must come before it.
    pub bones: Vec<BoneDesc>,
    /// Whether bones that are not directly jointed collide with each other.
    pub self_collision: bool,
}

/// A built figure: the bodies and joints of its bones, and what is needed to drive them.
#[derive(Clone, Debug)]
pub struct Figure {
    bodies: Vec<BodyHandle>,
    joints: Vec<Option<JointHandle>>,
    /// Bind rotation of each bone relative to its parent.
    bind_local: Vec<Quat>,
    /// Per-bone drive strength, 0 to 1.
    strength: Vec<Fixed>,
    blend: Fixed,
}

impl Figure {
    /// Creates one dynamic body per bone at `root * bone.pose` and a six-degree-of-freedom
    /// joint from each bone to its parent: anchors locked together, twist and swing limited,
    /// and an angular drive holding the bind pose until targets are set.
    ///
    /// # Errors
    ///
    /// [`RigidError::InvalidFigure`] for an empty description or a parent index that is not
    /// an earlier bone; shape errors from [`World::create_collider`]. Nothing is left in the
    /// world on error.
    pub fn build(
        world: &mut World,
        desc: &FigureDesc,
        root: Transform3,
    ) -> Result<Self, RigidError> {
        if desc.bones.is_empty()
            || desc
                .bones
                .iter()
                .enumerate()
                .any(|(i, b)| b.parent.is_some_and(|p| p >= i))
        {
            return Err(RigidError::InvalidFigure);
        }
        let group = if desc.self_collision {
            0
        } else {
            world.new_collision_group()
        };
        let mut figure = Self {
            bodies: Vec::with_capacity(desc.bones.len()),
            joints: Vec::with_capacity(desc.bones.len()),
            bind_local: Vec::with_capacity(desc.bones.len()),
            strength: vec![Fixed::ONE; desc.bones.len()],
            blend: Fixed::ONE,
        };
        for bone in &desc.bones {
            let pose = root * bone.pose;
            let body = world.create_body(
                &BodyDesc::dynamic()
                    .at(pose.translation)
                    .rotated(pose.rotation),
            );
            figure.bodies.push(body);
            let collider = ColliderDesc::new(bone.shape.clone())
                .at(bone.shape_local)
                .with_mass(bone.mass)
                .with_material(bone.material)
                .with_filter(bone.filter)
                .with_group(group);
            if let Err(error) = world.create_collider(body, &collider) {
                figure.remove(world);
                return Err(error);
            }
            let Some(parent) = bone.parent else {
                figure.joints.push(None);
                figure.bind_local.push(Quat::IDENTITY);
                continue;
            };
            let parent_pose = root * desc.bones[parent].pose;
            let bind_local = (parent_pose.rotation.conjugate() * pose.rotation).normalize();
            let frame = Transform3::new(root.apply(bone.joint_anchor), pose.rotation);
            let six = SixDof {
                linear: [AxisMotion::Locked; 3],
                twist: AxisMotion::Limited,
                twist_limit: bone.twist_limit,
                swing_y: AxisMotion::Limited,
                swing_z: AxisMotion::Limited,
                swing_limit: bone.swing_limit,
                drive: Some(AngularDrive {
                    target: Quat::IDENTITY,
                    stiffness: bone.drive.stiffness,
                    damping: bone.drive.damping,
                    max_force: bone.max_force,
                }),
                ..SixDof::default()
            };
            let joint = JointDesc::new(figure.bodies[parent], body, JointKind::Generic(six))
                .at_world(world, frame);
            match world.create_joint(&joint) {
                Ok(handle) => figure.joints.push(Some(handle)),
                Err(error) => {
                    figure.remove(world);
                    return Err(error);
                }
            }
            figure.bind_local.push(bind_local);
        }
        Ok(figure)
    }

    /// Number of bones.
    #[must_use]
    pub fn bone_count(&self) -> usize {
        self.bodies.len()
    }

    /// The body of a bone.
    #[must_use]
    pub fn body(&self, bone: usize) -> Option<BodyHandle> {
        self.bodies.get(bone).copied()
    }

    /// The joint from a bone to its parent (`None` for the root).
    #[must_use]
    pub fn joint(&self, bone: usize) -> Option<JointHandle> {
        self.joints.get(bone).copied().flatten()
    }

    /// The current blend weight: 1 fully driven, 0 limp.
    #[must_use]
    pub fn blend(&self) -> Fixed {
        self.blend
    }

    /// Sets every bone's drive target from an array of local rotations (each bone relative
    /// to its parent, as an animation pose stores them) and a per-bone strength in `0..=1`
    /// that scales that bone's drive. Bones beyond the end of either slice keep what they had.
    pub fn set_targets(&mut self, world: &mut World, local_rotations: &[Quat], strength: &[Fixed]) {
        for bone in 0..self.bodies.len() {
            if let Some(s) = strength.get(bone) {
                self.strength[bone] = (*s).clamp(Fixed::ZERO, Fixed::ONE);
            }
            let Some(joint) = self.joints[bone].and_then(|j| world.joint_mut(j)) else {
                continue;
            };
            if let Some(local) = local_rotations.get(bone) {
                // The joint measures rotation relative to the bind pose.
                joint.set_drive_target(self.bind_local[bone].conjugate() * *local);
            }
            joint.drive_scale = self.blend * self.strength[bone];
        }
    }

    /// Blends the whole figure between fully driven (`1`) and limp (`0`, joint limits only).
    pub fn set_blend(&mut self, world: &mut World, weight: Fixed) {
        self.blend = weight.clamp(Fixed::ZERO, Fixed::ONE);
        for bone in 0..self.bodies.len() {
            if let Some(joint) = self.joints[bone].and_then(|j| world.joint_mut(j)) {
                joint.drive_scale = self.blend * self.strength[bone];
            }
        }
    }

    /// World pose of a bone's body.
    #[must_use]
    pub fn bone_transform(&self, world: &World, bone: usize) -> Option<Transform3> {
        world
            .body(*self.bodies.get(bone)?)
            .map(crate::Body::transform)
    }

    /// World poses of every bone, in bone order, written into `out` (cleared first).
    pub fn bone_transforms(&self, world: &World, out: &mut Vec<Transform3>) {
        out.clear();
        for body in &self.bodies {
            out.push(
                world
                    .body(*body)
                    .map_or(Transform3::IDENTITY, crate::Body::transform),
            );
        }
    }

    /// Removes the figure's bodies, colliders and joints from the world.
    pub fn remove(self, world: &mut World) {
        for body in self.bodies {
            world.remove_body(body);
        }
    }
}
