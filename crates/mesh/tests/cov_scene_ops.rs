#![allow(clippy::assert_is_empty)]
//! The scene's own operations: sampling a track, posing a clip, walking
//! the hierarchy, validating every table, flattening, bounding, rescaling
//! and turning a model upright.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use renew_math::{Mat4, Vec3};
use renew_mesh::scene::{
    self, Clip, Interpolation, Light, LightKind, MeshInfo, Node, Projection, Property, Scene,
    SceneError, Skin, TextureSlot, TextureTransform, Track,
};
use renew_mesh::{MeshData, Submesh};

#[path = "shared/cov_rich_scene.rs"]
mod rich;

fn near(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len(), "{a:?} vs {b:?}");
    for (x, y) in a.iter().zip(b) {
        assert!((x - y).abs() < 1e-4, "{a:?} vs {b:?}");
    }
}

fn track(
    property: Property,
    interpolation: Interpolation,
    width: u32,
    times: &[f32],
    values: &[f32],
) -> Track {
    Track {
        node: 0,
        property,
        interpolation,
        width,
        times: times.to_vec(),
        values: values.to_vec(),
    }
}

fn sampled(track: &Track, time: f32, start: &[f32]) -> Vec<f32> {
    let mut out = start.to_vec();
    track.sample(time, &mut out);
    out
}

#[test]
fn a_linear_track_blends_between_keys_and_clamps_outside_them() {
    let t = track(
        Property::Translation,
        Interpolation::Linear,
        3,
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 2.0, 4.0, 6.0],
    );
    near(&sampled(&t, 0.5, &[9.0; 3]), &[1.0, 2.0, 3.0]);
    near(&sampled(&t, -1.0, &[9.0; 3]), &[0.0, 0.0, 0.0]);
    near(&sampled(&t, 7.0, &[9.0; 3]), &[2.0, 4.0, 6.0]);
    near(&sampled(&t, f32::NAN, &[9.0; 3]), &[0.0, 0.0, 0.0]);
    assert_eq!(t.key_stride(), 3);
    assert_eq!(t.key_value(1), Some(&[2.0, 4.0, 6.0][..]));
    assert_eq!(t.key_value(2), None);
}

#[test]
fn a_track_that_cannot_be_evaluated_leaves_the_output_alone() {
    let good = track(
        Property::Translation,
        Interpolation::Linear,
        3,
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 2.0, 4.0, 6.0],
    );
    // An output shorter than the width.
    assert_eq!(sampled(&good, 0.5, &[9.0, 9.0]), vec![9.0, 9.0]);
    // No keys at all.
    let empty = track(Property::Translation, Interpolation::Linear, 3, &[], &[]);
    assert_eq!(sampled(&empty, 0.5, &[9.0; 3]), vec![9.0; 3]);
    // A width of zero.
    let narrow = track(Property::Weights, Interpolation::Linear, 0, &[0.0], &[]);
    assert_eq!(sampled(&narrow, 0.0, &[9.0; 3]), vec![9.0; 3]);
    // Times that promise keys the values do not hold: the key before the
    // time is missing, so nothing is written.
    let short = track(
        Property::Translation,
        Interpolation::Linear,
        3,
        &[0.0, 1.0, 2.0],
        &[1.0, 2.0, 3.0],
    );
    assert_eq!(sampled(&short, 1.5, &[9.0; 3]), vec![9.0; 3]);
    // The key after the time is missing: the key before holds.
    near(&sampled(&short, 0.5, &[9.0; 3]), &[1.0, 2.0, 3.0]);
    let cubic_short = track(
        Property::Translation,
        Interpolation::CubicSpline,
        3,
        &[0.0, 1.0],
        &[0.0; 9],
    );
    near(&sampled(&cubic_short, 0.5, &[9.0; 3]), &[0.0; 3]);
}

#[test]
fn a_step_track_holds_and_a_cubic_track_follows_its_tangents() {
    let step = track(
        Property::Scale,
        Interpolation::Step,
        3,
        &[0.0, 1.0],
        &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0],
    );
    near(&sampled(&step, 0.99, &[0.0; 3]), &[1.0; 3]);

    // In-tangent, value, out-tangent for each key. Hermite with zero
    // tangents is the smoothstep of the values.
    let cubic = track(
        Property::Translation,
        Interpolation::CubicSpline,
        3,
        &[0.0, 2.0],
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 4.0, 4.0, 4.0, 0.0, 0.0,
            0.0,
        ],
    );
    near(&sampled(&cubic, 1.0, &[0.0; 3]), &[2.0; 3]);
    assert_eq!(cubic.key_stride(), 9);
    assert_eq!(cubic.key_value(1), Some(&[4.0, 4.0, 4.0][..]));
}

#[test]
fn rotations_blend_on_the_shortest_arc_and_stay_unit_length() {
    let (s, c) = (
        core::f32::consts::FRAC_PI_4.sin(),
        core::f32::consts::FRAC_PI_4.cos(),
    );
    // The second key is the same turn written with the opposite sign.
    let t = track(
        Property::Rotation,
        Interpolation::Linear,
        4,
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 1.0, -s, 0.0, 0.0, -c],
    );
    let (half_sine, half_cosine) = (
        (core::f32::consts::FRAC_PI_8).sin(),
        (core::f32::consts::FRAC_PI_8).cos(),
    );
    near(
        &sampled(&t, 0.5, &[0.0; 4]),
        &[half_sine, 0.0, 0.0, half_cosine],
    );

    // Two nearly equal rotations take the straight-line path.
    let close = track(
        Property::Rotation,
        Interpolation::Linear,
        4,
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0001, 1.0],
    );
    let mid = sampled(&close, 0.5, &[0.0; 4]);
    let length = mid.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((length - 1.0).abs() < 1e-5);
    assert!((mid[2] - 0.00005).abs() < 1e-6);

    // A spline through the same two rotations stays a unit quaternion.
    let cubic = track(
        Property::Rotation,
        Interpolation::CubicSpline,
        4,
        &[0.0, 1.0],
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, s, 0.0,
            0.0, c, 0.0, 0.0, 0.0, 0.0,
        ],
    );
    let mid = sampled(&cubic, 0.5, &[0.0; 4]);
    let length = mid.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((length - 1.0).abs() < 1e-5);

    // A spline whose blend collapses to nothing falls back to identity.
    let collapsed = track(
        Property::Rotation,
        Interpolation::CubicSpline,
        4,
        &[0.0, 1.0],
        &[0.0; 24],
    );
    near(&sampled(&collapsed, 0.5, &[5.0; 4]), &[0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn a_clip_poses_the_nodes_its_tracks_name_and_skips_the_rest() {
    let mut nodes = vec![Node::default(), Node::default()];
    let mut weights = track(
        Property::Weights,
        Interpolation::Linear,
        2,
        &[0.0, 1.0],
        &[0.0, 1.0, 1.0, 0.0],
    );
    weights.node = 1;
    let mut translation = track(
        Property::Translation,
        Interpolation::Linear,
        3,
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 2.0, 2.0, 2.0],
    );
    translation.node = 0;
    let mut scale = track(
        Property::Scale,
        Interpolation::Step,
        3,
        &[0.0],
        &[3.0, 3.0, 3.0],
    );
    scale.node = 0;
    let mut rotation = track(
        Property::Rotation,
        Interpolation::Step,
        4,
        &[0.0],
        &[0.0, 1.0, 0.0, 0.0],
    );
    rotation.node = 1;
    let mut missing = translation.clone();
    missing.node = 9;
    // A morph track whose width the values cannot fill is not applied.
    let mut greedy = weights.clone();
    greedy.node = 0;
    greedy.width = 100;
    let clip = Clip {
        name: None,
        duration: 1.0,
        tracks: vec![translation, scale, rotation, weights, missing, greedy],
    };
    clip.apply(0.5, &mut nodes);
    near(&nodes[0].translation, &[1.0, 1.0, 1.0]);
    near(&nodes[0].scale, &[3.0, 3.0, 3.0]);
    assert!(nodes[0].weights.is_empty());
    near(&nodes[1].rotation, &[0.0, 1.0, 0.0, 0.0]);
    near(&nodes[1].weights, &[0.5, 0.5]);
}

#[test]
fn world_matrices_survive_child_lists_that_name_nothing_or_repeat() {
    let nodes = vec![
        Node {
            translation: [1.0, 0.0, 0.0],
            children: vec![1, 1, 9],
            ..Node::default()
        },
        Node {
            parent: Some(0),
            translation: [0.0, 2.0, 0.0],
            ..Node::default()
        },
    ];
    let world = scene::world_matrices(&nodes);
    near(&world[1].translation().to_array(), &[1.0, 2.0, 0.0]);

    let scene = Scene {
        nodes,
        ..Scene::default()
    };
    // The nonexistent child and the repeated one are each skipped.
    assert_eq!(scene.parents_first(), vec![0, 1]);
    let mut again = Vec::new();
    scene::world_matrices_into(&scene.nodes, &scene.parents_first(), &mut again);
    near(&again[1].translation().to_array(), &[1.0, 2.0, 0.0]);
}

#[test]
fn skin_queries_answer_for_broken_input_without_panicking() {
    let scene = Scene {
        nodes: vec![
            Node {
                name: Some("root".to_owned()),
                children: vec![1],
                ..Node::default()
            },
            Node {
                name: Some("middle".to_owned()),
                parent: Some(0),
                children: vec![2],
                ..Node::default()
            },
            Node {
                name: Some("tip".to_owned()),
                parent: Some(1),
                ..Node::default()
            },
            // Two nodes that name each other as parent.
            Node {
                parent: Some(4),
                ..Node::default()
            },
            Node {
                parent: Some(3),
                ..Node::default()
            },
            Node {
                parent: Some(3),
                ..Node::default()
            },
        ],
        skins: vec![
            Skin {
                joints: vec![0, 2, 77],
                inverse_bind: vec![Mat4::IDENTITY; 3],
                ..Skin::default()
            },
            Skin {
                joints: vec![5],
                inverse_bind: vec![Mat4::IDENTITY],
                ..Skin::default()
            },
        ],
        clips: vec![Clip {
            name: Some("idle".to_owned()),
            ..Clip::default()
        }],
        ..Scene::default()
    };
    // The tip's nearest ancestor that is a joint skips the middle node;
    // a joint that is not a node has no ancestor.
    assert_eq!(scene.skin_parents(0), vec![None, Some(0), None]);
    // A parent chain that loops ends instead of spinning.
    assert_eq!(scene.skin_parents(1), vec![None]);
    assert!(scene.skin_parents(9).is_empty());

    assert_eq!(scene.find_node("tip"), Some(2));
    assert_eq!(scene.find_node("nothing"), None);
    assert_eq!(scene.find_clip("idle"), Some(0));
    assert_eq!(scene.find_clip("nothing"), None);

    let world = scene.world_matrices();
    let mut palette = vec![Mat4::IDENTITY; 8];
    scene.skin_matrices_into(9, &world, &mut palette);
    assert!(palette.is_empty(), "an unknown skin leaves nothing behind");
    scene.skin_matrices_into(0, &world[..1], &mut palette);
    assert_eq!(palette.len(), 3);
    assert_eq!(
        palette[1],
        Mat4::IDENTITY,
        "a joint past the table is identity"
    );
    assert!(scene.skin_matrices(9, &world).is_empty());
    assert_eq!(scene.skin_matrices(0, &world), palette_of(&scene, &world));
}

fn palette_of(scene: &Scene, world: &[Mat4]) -> Vec<Mat4> {
    let mut out = Vec::new();
    scene.skin_matrices_into(0, world, &mut out);
    out
}

#[test]
fn a_texture_transform_has_a_matrix_form_that_agrees_with_applying_it() {
    let transform = TextureTransform {
        offset: [0.25, -0.5],
        rotation: 0.7,
        scale: [2.0, 3.0],
    };
    let uniform = TextureTransform {
        scale: [2.0, 2.0],
        ..transform
    };
    let rows = uniform.rows();
    for uv in [[0.0, 0.0], [1.0, 0.5], [-2.0, 4.0]] {
        let by_rows = [
            rows[0][0] * uv[0] + rows[0][1] * uv[1] + rows[0][2],
            rows[1][0] * uv[0] + rows[1][1] * uv[1] + rows[1][2],
        ];
        near(&by_rows, &uniform.apply(uv));
    }
    assert_eq!(
        TextureTransform::default().rows(),
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
    );
}

#[test]
fn a_default_light_is_a_white_point_light_of_unit_intensity() {
    let light = Light::default();
    assert_eq!(light.name, None);
    assert_eq!(light.color, [1.0; 3]);
    assert_eq!(light.intensity, 1.0);
    assert_eq!(light.range, None);
    assert_eq!(light.kind, LightKind::Point);
}

#[test]
fn every_scene_error_says_where_it_found_the_fault() {
    let cases = [
        (
            SceneError::Mesh {
                mesh: 2,
                error: renew_mesh::MeshDataError::IndexCount(4),
            },
            "mesh 2: 4 indices do not make whole triangles",
        ),
        (
            SceneError::Index {
                table: "nodes",
                index: 5,
                count: 2,
            },
            "`nodes[5]` of a table holding 2",
        ),
        (
            SceneError::Shape {
                what: "skin",
                index: 1,
            },
            "skin 1 has streams whose lengths disagree",
        ),
        (
            SceneError::Hierarchy { node: 3 },
            "node 3 has parent and child links that disagree or loop",
        ),
        (
            SceneError::NotFinite { what: "a light" },
            "a light holds a number that is not finite",
        ),
        (
            SceneError::NotJson {
                what: "node",
                index: 0,
            },
            "the extras of node 0 are not a JSON value",
        ),
        (
            SceneError::TooLarge {
                needed: 10,
                limit: 4,
            },
            "the result would hold 10 bytes, past the limit of 4 it was given",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn held_bytes_counts_capacity_of_every_table_including_points() {
    assert_eq!(Scene::default().held_bytes(), 0);
    let base = rich::rich_scene();
    let before = base.held_bytes();
    assert!(before > 0);
    let mut grown = base.clone();
    grown.mesh_info[0].points[0].positions.reserve_exact(100);
    let after_positions = grown.held_bytes();
    assert!(after_positions >= before + 100 * 12);
    grown.mesh_info[0].points[0].colors.reserve_exact(100);
    assert!(grown.held_bytes() >= after_positions + 100 * 16);
}

/// What `validate` says about the rich scene after one thing is broken.
fn broken(edit: impl FnOnce(&mut Scene)) -> SceneError {
    let mut scene = rich::rich_scene();
    edit(&mut scene);
    scene.validate().expect_err("the edit breaks the scene")
}

#[test]
fn validate_names_each_rule_the_tables_can_break() {
    rich::rich_scene().validate().unwrap();

    let shape = |what, index| SceneError::Shape { what, index };
    let not_finite = |what| SceneError::NotFinite { what };
    assert_eq!(
        broken(|s| {
            s.mesh_info.pop();
        }),
        shape("mesh info table", 0)
    );
    assert_eq!(
        broken(|s| {
            s.materials[0].base_color_texture = Some(TextureSlot {
                texture: 0,
                uv_set: 2,
                transform: None,
            });
        }),
        SceneError::Index {
            table: "texture coordinate sets",
            index: 2,
            count: 2
        }
    );
    assert_eq!(
        broken(|s| {
            if let Some(slot) = &mut s.materials[0].base_color_texture
                && let Some(transform) = &mut slot.transform
            {
                transform.offset[0] = f32::NAN;
            }
        }),
        not_finite("a texture transform")
    );
    assert_eq!(
        broken(|s| s.materials[1].roughness = f32::INFINITY),
        not_finite("a material")
    );
    assert_eq!(
        broken(|s| {
            s.skins[0].inverse_bind.pop();
        }),
        shape("skin", 0)
    );
    assert_eq!(
        broken(|s| s.skins[0].inverse_bind[0].cols[0].x = f32::NAN),
        not_finite("an inverse bind matrix")
    );
    assert_eq!(
        broken(|s| s.clips[0].tracks[0].values[0] = f32::NAN),
        not_finite("an animation track")
    );
    assert_eq!(
        broken(|s| s.clips[0].duration = f32::INFINITY),
        not_finite("a clip duration")
    );
    assert_eq!(
        broken(|s| {
            s.cameras[2].projection = Projection::Orthographic {
                xmag: f32::NAN,
                ymag: 1.0,
                znear: 0.1,
                zfar: 2.0,
            };
        }),
        not_finite("a camera")
    );
    assert_eq!(
        broken(|s| s.lights[0].intensity = f32::NAN),
        not_finite("a light")
    );
    assert_eq!(
        broken(|s| s.mesh_info[0].morph_targets[0]
            .positions
            .pop()
            .map_or((), drop)),
        shape("mesh", 0)
    );
    assert_eq!(
        broken(|s| {
            s.mesh_info[0].morph_weights.pop();
        }),
        shape("mesh", 0)
    );
    assert_eq!(
        broken(|s| s.mesh_info[0].lines[0].indices.push(0)),
        shape("mesh", 0)
    );
    assert_eq!(
        broken(|s| {
            s.mesh_info[0].points[0].colors.pop();
        }),
        shape("mesh", 0)
    );
    assert_eq!(
        broken(|s| s.meshes[0].positions[0][0] = f32::NAN),
        not_finite("a vertex stream")
    );
    assert_eq!(
        broken(|s| s.nodes[0].weights = vec![0.5]),
        shape("node morph weights", 0)
    );
    // A child listed under the wrong parent.
    assert_eq!(
        broken(|s| s.nodes[1].parent = Some(2)),
        SceneError::Hierarchy { node: 1 }
    );
    // A node that names a parent which does not list it.
    assert_eq!(
        broken(|s| {
            s.nodes[4].parent = Some(0);
            s.roots.pop();
        }),
        SceneError::Hierarchy { node: 4 }
    );
}

#[test]
fn a_parent_chain_that_loops_is_refused() {
    let scene = Scene {
        nodes: vec![
            Node {
                parent: Some(1),
                children: vec![1],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                children: vec![0],
                ..Node::default()
            },
        ],
        ..Scene::default()
    };
    assert_eq!(scene.validate(), Err(SceneError::Hierarchy { node: 0 }));
}

fn skinned_scene(mirror: bool) -> Scene {
    let mesh = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
        joints: vec![[0, 1, 0, 0]; 3],
        weights: vec![[0.5, 0.5, 0.0, 0.0]; 3],
        indices: vec![0, 1, 2],
        ..MeshData::default()
    };
    let flip = if mirror { -1.0 } else { 1.0 };
    let joint = |translation: [f32; 3]| Node {
        translation,
        scale: [flip, 1.0, 1.0],
        ..Node::default()
    };
    Scene {
        meshes: vec![mesh],
        mesh_info: vec![MeshInfo::default()],
        materials: vec![scene::Material::default()],
        nodes: vec![
            Node {
                mesh: Some(0),
                skin: Some(0),
                ..Node::default()
            },
            joint([0.0, 0.0, 0.0]),
            joint([0.0, 0.0, 0.0]),
        ],
        roots: vec![0, 1, 2],
        skins: vec![Skin {
            joints: vec![1, 2],
            inverse_bind: vec![Mat4::IDENTITY; 2],
            ..Skin::default()
        }],
        ..Scene::default()
    }
}

#[test]
fn a_skinned_mesh_is_flattened_and_bounded_where_its_skin_puts_it() {
    let mut scene = skinned_scene(false);
    scene.nodes[1].translation = [2.0, 0.0, 0.0];
    scene.nodes[2].translation = [0.0, 2.0, 0.0];
    scene.validate().unwrap();
    let flat = scene.flatten();
    // Each vertex is the average of the two joints' moves.
    near(&flat.positions[0], &[1.0, 1.0, 0.0]);
    near(&flat.positions[1], &[2.0, 1.0, 0.0]);
    near(&flat.positions[2], &[1.0, 2.0, 0.0]);
    assert_eq!(flat.indices, vec![0, 1, 2]);
    assert!(flat.joints.is_empty() && flat.weights.is_empty());
    near(&flat.normals[0], &[0.0, 0.0, 1.0]);
    near(&flat.tangents[0], &[1.0, 0.0, 0.0, 1.0]);
    let (low, high) = scene.bounds().unwrap();
    near(&low, &[1.0, 1.0, 0.0]);
    near(&high, &[2.0, 2.0, 0.0]);
}

#[test]
fn a_skin_that_mirrors_turns_the_triangles_and_the_tangent_sign_back() {
    let scene = skinned_scene(true);
    let flat = scene.flatten();
    near(&flat.positions[1], &[-1.0, 0.0, 0.0]);
    near(&flat.normals[1], &[0.0, 0.0, 1.0]);
    near(&flat.tangents[1], &[-1.0, 0.0, 0.0, -1.0]);
    assert_eq!(
        flat.indices,
        vec![0, 2, 1],
        "the mirrored triangle is turned"
    );
}

#[test]
fn a_skinned_mesh_whose_joint_streams_are_short_stays_where_it_is() {
    let mut scene = skinned_scene(false);
    scene.nodes[1].translation = [5.0, 0.0, 0.0];
    scene.meshes[0].joints.truncate(1);
    scene.meshes[0].weights.truncate(1);
    // The joint streams do not cover the vertices, so the extracted part
    // carries none, and nothing moves it.
    let flat = scene.flatten();
    near(&flat.positions[1], &[1.0, 0.0, 0.0]);
    near(&flat.tangents[0], &[1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn flattening_groups_by_material_and_computes_missing_normals() {
    let mesh = MeshData {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
        uv0: vec![[0.0; 2]; 4],
        uv1: vec![[1.0; 2]; 4],
        colors: vec![[1.0; 4]; 4],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![
            Submesh {
                first_index: 0,
                index_count: 3,
                material: 1,
            },
            Submesh {
                first_index: 3,
                index_count: 3,
                material: 0,
            },
        ],
        ..MeshData::default()
    };
    let scene = Scene {
        meshes: vec![mesh],
        mesh_info: vec![MeshInfo::default()],
        materials: vec![scene::Material::default(); 2],
        nodes: vec![
            Node {
                mesh: Some(0),
                translation: [0.0, 0.0, 4.0],
                ..Node::default()
            },
            Node::default(),
        ],
        roots: vec![0, 99, 0],
        ..Scene::default()
    };
    let parts = scene.flatten_by_material();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].submeshes[0].material, 0);
    assert_eq!(parts[1].submeshes[0].material, 1);
    for part in &parts {
        assert_eq!(part.normals.len(), part.positions.len());
        assert_eq!(part.tangents.len(), part.positions.len());
        assert_eq!(part.uv1.len(), part.positions.len());
        assert!(part.positions.iter().all(|p| p[2] >= 4.0));
    }
    assert_eq!(scene.flatten().submeshes.len(), 2);
    assert_eq!(
        scene.flatten_bytes(),
        (4 * (24 + 16 + 8 + 8 + 16) + 6 * 4) as u64
    );
    assert!(matches!(
        scene.try_flatten(10),
        Err(SceneError::TooLarge { limit: 10, .. })
    ));
    assert_eq!(
        scene.try_flatten(1 << 20).unwrap().positions.len(),
        scene.flatten().positions.len()
    );
}

#[test]
fn a_run_that_names_vertices_the_mesh_lacks_contributes_nothing() {
    let mesh = MeshData {
        positions: vec![[0.0; 3]; 3],
        indices: vec![0, 1, 7],
        ..MeshData::default()
    };
    let scene = Scene {
        meshes: vec![mesh],
        mesh_info: vec![MeshInfo::default()],
        materials: vec![scene::Material::default()],
        nodes: vec![Node {
            mesh: Some(0),
            ..Node::default()
        }],
        roots: vec![0],
        ..Scene::default()
    };
    assert!(scene.flatten().positions.is_empty());
}

#[test]
fn bounds_of_a_scene_with_nothing_to_place_is_none() {
    let scene = Scene {
        meshes: vec![MeshData::default()],
        mesh_info: vec![MeshInfo::default()],
        nodes: vec![Node {
            mesh: Some(0),
            ..Node::default()
        }],
        roots: vec![0],
        ..Scene::default()
    };
    assert_eq!(scene.bounds(), None);
}

#[test]
fn rescaling_moves_every_length_and_no_angle() {
    let mut scene = rich::rich_scene();
    scene.mesh_info[0].lines[0].positions[1] = [1.0, 2.0, 3.0];
    let original = scene.clone();
    scene.apply_scale(f32::NAN);
    scene.apply_scale(0.0);
    scene.apply_scale(-2.0);
    assert_eq!(
        scene, original,
        "a factor that is not a size changes nothing"
    );

    scene.apply_scale(2.0);
    near(&scene.meshes[0].positions[1], &[2.0, 0.0, 0.0]);
    near(
        &scene.mesh_info[0].morph_targets[0].positions[0],
        &[0.0, 0.0, 0.2],
    );
    near(&scene.mesh_info[0].lines[0].positions[1], &[2.0, 4.0, 6.0]);
    near(&scene.mesh_info[0].points[0].positions[1], &[4.0; 3]);
    near(&scene.nodes[0].translation, &[2.0, 4.0, 6.0]);
    near(&scene.nodes[0].scale, &original.nodes[0].scale);
    near(
        &scene.skins[0].inverse_bind[1].translation().to_array(),
        &[4.0, 0.0, 0.0],
    );
    near(&scene.clips[0].tracks[0].values[3..], &[2.0, 4.0, 6.0]);
    assert_eq!(
        scene.clips[0].tracks[2].values, original.clips[0].tracks[2].values,
        "a scale track is not a length"
    );
    match scene.cameras[0].projection {
        Projection::Perspective { znear, zfar, .. } => {
            assert!((znear - 0.2).abs() < 1e-6);
            assert_eq!(zfar, None);
        }
        Projection::Orthographic { .. } => panic!("camera 0 is perspective"),
    }
    match scene.cameras[1].projection {
        Projection::Perspective { zfar, .. } => assert_eq!(zfar, Some(100.0)),
        Projection::Orthographic { .. } => panic!("camera 1 is perspective"),
    }
    match scene.cameras[2].projection {
        Projection::Orthographic {
            xmag,
            ymag,
            znear,
            zfar,
        } => near(&[xmag, ymag, znear, zfar], &[4.0, 6.0, 0.2, 18.0]),
        Projection::Perspective { .. } => panic!("camera 2 is orthographic"),
    }
    assert_eq!(
        scene.lights[0].intensity, 1.0,
        "a directional light has no distance"
    );
    assert_eq!(scene.lights[1].intensity, 4.0);
    assert_eq!(scene.lights[1].range, Some(20.0));
}

#[test]
fn turning_a_model_upright_rotates_roots_and_the_tracks_that_drive_them() {
    let root_track = |property, width, values: &[f32], node| Track {
        node,
        property,
        interpolation: Interpolation::Linear,
        width,
        times: vec![0.0],
        values: values.to_vec(),
    };
    let mut scene = Scene {
        nodes: vec![
            Node {
                translation: [1.0, 2.0, 3.0],
                children: vec![1],
                ..Node::default()
            },
            Node {
                parent: Some(0),
                translation: [1.0, 2.0, 3.0],
                ..Node::default()
            },
        ],
        clips: vec![Clip {
            name: None,
            duration: 0.0,
            tracks: vec![
                root_track(Property::Translation, 3, &[1.0, 2.0, 3.0], 0),
                root_track(Property::Rotation, 4, &[0.0, 0.0, 0.0, 1.0], 0),
                root_track(Property::Scale, 3, &[2.0, 2.0, 2.0], 0),
                root_track(Property::Translation, 3, &[1.0, 2.0, 3.0], 1),
                root_track(Property::Translation, 3, &[1.0, 2.0, 3.0], 9),
            ],
        }],
        ..Scene::default()
    };
    scene.convert_z_up();
    let half = core::f32::consts::FRAC_1_SQRT_2;
    near(&scene.nodes[0].translation, &[1.0, 3.0, -2.0]);
    near(&scene.nodes[0].rotation, &[-half, 0.0, 0.0, half]);
    near(&scene.nodes[1].translation, &[1.0, 2.0, 3.0]);
    let tracks = &scene.clips[0].tracks;
    near(&tracks[0].values, &[1.0, 3.0, -2.0]);
    near(&tracks[1].values, &[-half, 0.0, 0.0, half]);
    near(&tracks[2].values, &[2.0, 2.0, 2.0]);
    near(&tracks[3].values, &[1.0, 2.0, 3.0]);
    near(&tracks[4].values, &[1.0, 2.0, 3.0]);
    // An upright point stays upright: +Z (authored up) becomes +Y.
    let up = Mat4::from_rotation_x(-core::f32::consts::FRAC_PI_2)
        .transform_point(Vec3::new(0.0, 0.0, 1.0));
    near(&up.to_array(), &[0.0, 1.0, 0.0]);
}

#[test]
fn a_child_whose_parent_link_is_missing_keeps_its_local_matrix() {
    let nodes = vec![
        Node {
            children: vec![1],
            translation: [1.0, 0.0, 0.0],
            ..Node::default()
        },
        Node {
            parent: None,
            translation: [0.0, 5.0, 0.0],
            ..Node::default()
        },
    ];
    let world = scene::world_matrices(&nodes);
    near(&world[1].translation().to_array(), &[0.0, 5.0, 0.0]);
}
