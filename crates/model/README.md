# renew-model

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/model) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Puts an imported glTF scene on screen. It joins three crates: `renew-mesh` (the imported `Scene`),
`renew-anim` (a fixed-point skeleton and clips) and `renew-render` (meshes, materials, textures,
skinning). It never reads a file: the caller imports the model and hands over the `Scene`.

## What exists

- `Rig`: the CPU side, no GPU needed. One `renew_anim::Skeleton` with a joint for every scene node,
  in parents-first order, so every glTF track lands on exactly one joint and rigid meshes, skins and
  attachments all read the same pose. The scene's clips become `renew_anim::Clip`s over that
  skeleton (translation, rotation and scale; step, linear and cubic spline), and each skin keeps its
  joint nodes and the file's inverse bind matrices.
- `Model`: the rig plus the renderer resources. A renderer mesh for every mesh a node reachable from
  the scene's roots shows, one renderer material per scene material, textures decoded with
  `renew-image` (once per image and colour space, larger ones downscaled), samplers made once per
  glTF sampler. `set_material` swaps in your own material for one slot.
- `Instance`: one posed copy. Sample a clip or drive the local pose yourself (an `Animator`, blends,
  IK), then `update` (local pose to model pose to `f32` node matrices to skin palettes), then `draw`.

```rust
let scene = renew_mesh::import::gltf(&bytes, &ImportOptions::default())?;
let model = Model::load(&mut renderer, &scene, &LoadOptions::default())?;
let mut fox = Instance::new(&model);
let run = model.rig().find_clip("Run").unwrap_or(0);
// every frame
fox.sample_f32(&model, run, seconds, LoopMode::Loop);
fox.update(&model);
fox.draw(&model, &mut frame, Mat4::from_scale(Vec3::splat(0.02)));
```

## Contract

- A scene that fails `Scene::validate` is refused (`ModelError::Scene`); so is one with more nodes
  than a skeleton holds (`ModelError::Anim`). The device refusing a resource is `ModelError::Render`,
  and whatever was created before is freed.
- Anything else that cannot be used is left out with one line in `Model::notes` (or the notes
  `Rig::from_scene` returns): a track that does not convert, keys closer than 1/65536 s, morph weight
  tracks, a mesh the renderer refuses, an image that does not decode (the texture's fallback image is
  tried first; the slot is left empty otherwise).
- Joint names are `"{node}:{name}"`. The skeleton's own inverse binds are identity; skinning uses the
  file's, per skin, in `f32`: `palette[j] = node_matrix(skin.joints[j]) * inverse_bind[j]`.
- A skinned mesh is drawn with the instance transform alone (glTF ignores the skinned node's own
  transform); a rigid mesh with the instance transform times its node's matrix.
- `Submesh::material` indexes `Model::materials`, the scene's default material included.
- Sampling, updating and drawing allocate nothing once the instance exists (the frame's own buffers
  grow once).
- Node matrices go through the fixed-point skeleton, so they carry its resolution (2^-16 per matrix
  entry and translation). Against the scene's own `f32` evaluation, sampled over every clip of two
  real skinned models, the largest difference was 7e-4 of the matrix's largest entry.

Material mapping: base colour, metallic, roughness, emissive and its strength, alpha mode, double
sided, unlit, normal scale, occlusion strength and the five texture slots carry over. Base colour and
emissive textures are sRGB, the others linear. The renderer has one UV transform and one sampler per
material: the base colour slot's (or the first textured slot's) applies to every texture, and a
material whose slots disagree gets a note.

## Not there

- Morph targets (weights tracks are skipped), line and point primitives.
- A second UV set: such slots read the first set (noted).
- Transmission is drawn as alpha blending (base alpha times `1 - 0.8 * transmission`); clearcoat,
  sheen and specular are not drawn.
- Cameras and lights of the file are not turned into renderer views or lights.
- A glTF sampler without mip filtering still reads mips (textures always get a full chain).

## Using renew-model 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-model = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-model --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
