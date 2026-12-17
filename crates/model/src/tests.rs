//! Rig and instance checks against the scene's own `f32` evaluation.

use renew_anim::LoopMode;
use renew_fixed::Fixed;
use renew_math::Mat4;
use renew_mesh::scene::{self, Interpolation, Node, Property, Scene, Skin, Track};

use crate::{Instance, Rig};

fn node(name: &str, parent: Option<u32>, children: &[u32], translation: [f32; 3]) -> Node {
    Node {
        name: Some(name.to_owned()),
        parent,
        children: children.to_vec(),
        translation,
        ..Node::default()
    }
}

fn track(
    node: u32,
    property: Property,
    interpolation: Interpolation,
    times: &[f32],
    values: &[f32],
) -> Track {
    Track {
        node,
        property,
        interpolation,
        width: if property == Property::Rotation { 4 } else { 3 },
        times: times.to_vec(),
        values: values.to_vec(),
    }
}

/// A small hierarchy listed out of order (children before parents), one
/// clip with step, linear and cubic tracks, and one skin over three nodes.
fn sample_scene() -> Scene {
    let (s, c) = (0.5_f32.sin(), 0.5_f32.cos());
    let mut nodes = vec![
        // 0: arm, child of hip (2), parent of hand (3)
        node("arm", Some(2), &[3], [0.0, 1.0, 0.0]),
        // 1: a second root, no children
        node("prop", None, &[], [2.0, 0.0, -1.0]),
        // 2: hip, root
        node("hip", None, &[0], [0.5, 1.0, 0.0]),
        // 3: hand, child of arm
        node("hand", Some(0), &[], [0.0, 0.5, 0.25]),
    ];
    nodes[0].rotation = [s, 0.0, 0.0, c];
    nodes[2].scale = [1.5, 1.5, 1.5];
    nodes[3].scale = [1.0, 2.0, 0.5];

    let half = std::f32::consts::FRAC_1_SQRT_2;
    let clip = scene::Clip {
        name: Some("wave".to_owned()),
        duration: 2.0,
        tracks: vec![
            track(
                0,
                Property::Rotation,
                Interpolation::Linear,
                &[0.0, 1.0, 2.0],
                &[
                    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, half, half, half, 0.0, 0.0, half,
                ],
            ),
            track(
                2,
                Property::Translation,
                Interpolation::Step,
                &[0.0, 0.5, 1.5],
                &[0.0, 1.0, 0.0, 0.25, 1.0, 0.0, -0.5, 1.2, 0.3],
            ),
            track(
                3,
                Property::Scale,
                Interpolation::Linear,
                &[0.25, 1.75],
                &[1.0, 1.0, 1.0, 0.5, 2.0, 1.0],
            ),
            track(
                1,
                Property::Translation,
                Interpolation::CubicSpline,
                &[0.0, 2.0],
                &[
                    0.0, 0.0, 0.0, 2.0, 0.0, -1.0, 0.5, 1.0, 0.0, // key 0: in, value, out
                    0.0, -1.0, 0.0, 3.0, 0.5, -1.0, 0.0, 0.0, 0.0, // key 1
                ],
            ),
        ],
    };

    let mut scene = Scene {
        nodes,
        roots: vec![2, 1],
        clips: vec![clip],
        ..Scene::default()
    };
    let world = scene.world_matrices();
    let joints = vec![2, 0, 3];
    let inverse_bind = joints
        .iter()
        .map(|&joint: &u32| world[joint as usize].inverse().unwrap_or(Mat4::IDENTITY))
        .collect();
    scene.skins.push(Skin {
        name: Some("body".to_owned()),
        joints,
        inverse_bind,
        skeleton: Some(2),
    });
    scene
}

fn assert_close(a: &Mat4, b: &Mat4, what: &str) {
    let (a, b) = (a.to_cols_array(), b.to_cols_array());
    for (x, y) in a.iter().zip(&b) {
        assert!((x - y).abs() < 1.0e-3, "{what}: {a:?} vs {b:?}");
    }
}

#[test]
fn sampled_node_matrices_and_palettes_match_the_scene() {
    let scene = sample_scene();
    let (rig, notes) = Rig::from_scene(&scene).expect("rig");
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(rig.skeleton().joint_count(), 4);
    assert_eq!(rig.find_clip("wave"), Some(0));
    assert!((rig.clip_duration(0) - 2.0).abs() < 1.0e-4);

    // The rest pose before any sampling.
    let mut instance = Instance::from_rig(&rig);
    let rest = scene.world_matrices();
    for (index, expected) in rest.iter().enumerate() {
        let index = u32::try_from(index).expect("index");
        assert_close(
            &instance.node_matrix(index).expect("node"),
            expected,
            "rest",
        );
    }

    for &time in &[0.0_f32, 0.3, 0.75, 1.1, 1.6, 1.9] {
        let mut posed = scene.nodes.clone();
        scene.clips[0].apply(time, &mut posed);
        let world = scene::world_matrices(&posed);

        instance.sample_rig(&rig, 0, Fixed::from_f32(time), LoopMode::Clamp);
        instance.update_rig(&rig);
        for (index, expected) in world.iter().enumerate() {
            let node = u32::try_from(index).expect("index");
            let what = format!("node {index} at {time} s");
            assert_close(&instance.node_matrix(node).expect("node"), expected, &what);
        }
        let palette = instance.palette(0);
        let skin = &scene.skins[0];
        assert_eq!(palette.len(), skin.joints.len());
        for (slot, matrix) in palette.iter().enumerate() {
            let expected = world[skin.joints[slot] as usize] * skin.inverse_bind[slot];
            assert_close(matrix, &expected, &format!("palette {slot} at {time} s"));
        }
    }
}

#[test]
fn joints_follow_the_hierarchy_whatever_the_file_order() {
    let scene = sample_scene();
    let (rig, _) = Rig::from_scene(&scene).expect("rig");
    let skeleton = rig.skeleton();
    let hip = rig.joint_of_node(2).expect("hip");
    let arm = rig.joint_of_node(0).expect("arm");
    let hand = rig.joint_of_node(3).expect("hand");
    assert_eq!(skeleton.parent(arm), Some(hip));
    assert_eq!(skeleton.parent(hand), Some(arm));
    assert_eq!(skeleton.parent(rig.joint_of_node(1).expect("prop")), None);
    assert!(hip < arm && arm < hand);
    assert_eq!(skeleton.name(arm), "0:arm");
    assert_eq!(rig.node_of_joint(hand), Some(3));
    assert_eq!(rig.skin_joint_count(0), 3);
}

#[test]
fn unusable_tracks_are_dropped_with_a_note() {
    let mut scene = sample_scene();
    let tracks = &mut scene.clips[0].tracks;
    // The same channel twice, and keys closer than a fixed-point tick.
    tracks.push(track(
        0,
        Property::Rotation,
        Interpolation::Linear,
        &[0.0],
        &[0.0, 0.0, 0.0, 1.0],
    ));
    tracks.push(track(
        3,
        Property::Translation,
        Interpolation::Linear,
        &[0.0, 0.000_001, 1.0],
        &[0.0; 9],
    ));
    let (rig, notes) = Rig::from_scene(&scene).expect("rig");
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.iter().any(|note| note.contains("dropped:")));
    assert!(notes.iter().any(|note| note.contains("1 key(s)")));
    assert_eq!(rig.clips().len(), 1);
}

#[test]
fn oversized_images_shrink_to_fit_keeping_their_shape() {
    assert_eq!(crate::model::fit(8192, 2048, 4096), Some((4096, 1024)));
    assert_eq!(crate::model::fit(5000, 1, 4096), Some((4096, 1)));
    assert_eq!(crate::model::fit(4096, 4096, 4096), None);
    assert_eq!(crate::model::fit(9000, 9000, 0), None);
}

fn triangle() -> renew_mesh::MeshData {
    renew_mesh::MeshData {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        ..renew_mesh::MeshData::default()
    }
}

fn skinned_triangle() -> renew_mesh::MeshData {
    renew_mesh::MeshData {
        joints: vec![[0, 0, 0, 0]; 3],
        weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
        ..triangle()
    }
}

/// A scene whose meshes are listed per node: `(mesh, skin)`.
fn mesh_scene(
    meshes: Vec<renew_mesh::MeshData>,
    nodes: &[(Option<u32>, Option<u32>)],
    skins: usize,
) -> Scene {
    let mut scene = Scene {
        mesh_info: vec![scene::MeshInfo::default(); meshes.len()],
        meshes,
        ..Scene::default()
    };
    for (index, &(mesh, skin)) in nodes.iter().enumerate() {
        scene.nodes.push(Node {
            mesh,
            skin,
            ..Node::default()
        });
        scene.roots.push(u32::try_from(index).expect("index"));
    }
    for _ in 0..skins {
        scene.skins.push(Skin {
            joints: vec![0],
            inverse_bind: vec![Mat4::IDENTITY],
            ..Skin::default()
        });
    }
    scene
}

#[test]
fn a_skin_and_a_mesh_that_disagree_are_drawn_rigid_or_in_the_bind_pose() {
    let scene = mesh_scene(
        vec![triangle(), skinned_triangle()],
        &[
            (Some(0), Some(0)),
            (Some(1), None),
            (Some(1), Some(0)),
            (Some(0), None),
        ],
        1,
    );
    let (rig, notes) = Rig::from_scene(&scene).expect("rig");
    assert_eq!(
        notes,
        [
            "node 0: names a skin but its mesh has no joint weights; drawn rigid",
            "node 1: its mesh has joint weights but the node names no skin; drawn in the bind pose",
        ]
    );
    assert_eq!(rig.skin_count(), 1);
    let drawn: Vec<(u32, u32, Option<usize>)> = rig
        .mesh_nodes()
        .iter()
        .map(|node| (node.node, node.mesh, node.skin))
        .collect();
    assert_eq!(
        drawn,
        [(0, 0, None), (1, 1, None), (2, 1, Some(0)), (3, 0, None)]
    );
}

#[test]
fn morph_weight_tracks_are_skipped_and_an_unnamed_clip_is_numbered() {
    let mut scene = mesh_scene(vec![triangle()], &[(Some(0), None)], 0);
    scene.mesh_info[0].morph_weights = vec![0.0; 2];
    scene.mesh_info[0].morph_targets = vec![
        scene::MorphTarget {
            positions: vec![[0.0; 3]; 3],
            ..scene::MorphTarget::default()
        };
        2
    ];
    scene.clips.push(scene::Clip {
        name: None,
        duration: 0.0,
        tracks: vec![
            Track {
                node: 0,
                property: Property::Weights,
                interpolation: Interpolation::Linear,
                width: 2,
                times: vec![0.0, 1.0],
                values: vec![0.0, 0.0, 1.0, 1.0],
            },
            track(0, Property::Translation, Interpolation::Linear, &[], &[]),
        ],
    });
    let (rig, notes) = Rig::from_scene(&scene).expect("rig");
    assert_eq!(rig.find_clip("clip 0"), Some(0));
    assert!(
        notes.iter().any(|note| note
            == "clip \"clip 0\": 1 morph weight track(s) skipped (morph targets are not animated)"),
        "{notes:?}"
    );
}

#[test]
fn clip_lookups_out_of_range_answer_nothing() {
    let (rig, _) = Rig::from_scene(&sample_scene()).expect("rig");
    assert_eq!(rig.clip_duration(5), 0.0);
    assert_eq!(rig.find_clip("missing"), None);
    assert_eq!(rig.joint_of_node(40), None);
    assert_eq!(rig.node_of_joint(40), None);
    assert_eq!(rig.skin_joint_count(3), 0);
    assert_eq!(rig.node_count(), 4);
    let instance = Instance::from_rig(&rig);
    assert_eq!(instance.palette(3).len(), 0);
    assert_eq!(instance.node_matrix(40), None);
    assert_eq!(instance.node_matrices().len(), 4);
}

#[test]
fn an_invalid_scene_is_a_scene_error_with_its_source() {
    let mut scene = sample_scene();
    scene.roots.push(99);
    let error = Rig::from_scene(&scene).expect_err("a root that does not exist");
    assert!(matches!(error, crate::ModelError::Scene(_)));
    assert!(
        error
            .to_string()
            .starts_with("the scene is not well formed: ")
    );
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn the_other_errors_name_their_cause_and_convert_from_it() {
    let anim = renew_anim::AnimError::TooManyJoints;
    let error = crate::ModelError::from(anim);
    assert!(
        error
            .to_string()
            .starts_with("the node hierarchy cannot be animated: ")
    );
    assert!(std::error::Error::source(&error).is_some());
    let error = crate::ModelError::from(renew_render::RenderError::OutputFormat);
    assert!(
        error
            .to_string()
            .starts_with("the renderer refused the model: ")
    );
    assert!(std::error::Error::source(&error).is_some());
}
