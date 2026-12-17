//! What can stop a model from loading.

use core::fmt;

use renew_anim::AnimError;
use renew_mesh::scene::SceneError;
use renew_render::RenderError;

/// Why a scene could not become a [`Rig`](crate::Rig) or a
/// [`Model`](crate::Model).
///
/// Only whole-model failures arrive here. A track, texture or mesh that
/// cannot be used is left out and described in the notes instead.
#[derive(Debug)]
#[non_exhaustive]
pub enum ModelError {
    /// The scene breaks one of its own rules, as
    /// [`Scene::validate`](renew_mesh::scene::Scene::validate) reports it.
    Scene(SceneError),
    /// The node hierarchy cannot become one skeleton (more nodes than a
    /// skeleton holds), or a clip cannot be assembled.
    Anim(AnimError),
    /// The renderer or the device refused a resource for a reason that is
    /// not the model's own data (out of memory, a lost device).
    Render(RenderError),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(error) => write!(f, "the scene is not well formed: {error}"),
            Self::Anim(error) => write!(f, "the node hierarchy cannot be animated: {error}"),
            Self::Render(error) => write!(f, "the renderer refused the model: {error}"),
        }
    }
}

impl std::error::Error for ModelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::Anim(error) => Some(error),
            Self::Render(error) => Some(error),
        }
    }
}

impl From<SceneError> for ModelError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<AnimError> for ModelError {
    fn from(error: AnimError) -> Self {
        Self::Anim(error)
    }
}

impl From<RenderError> for ModelError {
    fn from(error: RenderError) -> Self {
        Self::Render(error)
    }
}
