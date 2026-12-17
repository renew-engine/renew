//! Puts an imported glTF scene on screen: render meshes, materials and
//! textures, the node hierarchy as a fixed-point skeleton with its clips,
//! and the draws and skinning palettes of each frame.
//!
//! The caller imports the file (`renew_mesh::import`) and hands over the
//! [`Scene`](renew_mesh::scene::Scene). [`Rig::from_scene`] turns it into
//! a `renew_anim` skeleton with one joint per node plus the clips over it;
//! [`Model::load`] adds the renderer resources; an [`Instance`] per
//! character samples, updates and draws.
//!
//! ```ignore
//! let scene = renew_mesh::import::gltf(&bytes, &ImportOptions::default())?;
//! let model = Model::load(&mut renderer, &scene, &LoadOptions::default())?;
//! let mut fox = Instance::new(&model);
//! let run = model.rig().find_clip("Run").unwrap_or(0);
//! // every frame
//! fox.sample_f32(&model, run, seconds, LoopMode::Loop);
//! fox.update(&model);
//! fox.draw(&model, &mut frame, Mat4::from_scale(Vec3::splat(0.02)));
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod error;
mod instance;
mod model;
mod rig;

#[cfg(test)]
mod tests;

pub use error::ModelError;
pub use instance::Instance;
pub use model::{LoadOptions, Model};
pub use rig::Rig;
