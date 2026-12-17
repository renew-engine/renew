//! What can go wrong in the scene renderer.

use core::fmt;

/// Why a renderer call was refused.
#[derive(Debug)]
#[non_exhaustive]
pub enum RenderError {
    /// The device refused a buffer, image or frame.
    Device(renew_rhi::TargetError),
    /// The device refused a pipeline, sampler or bind group.
    Pipeline(renew_rhi::PipelineError),
    /// The mesh data breaks one of its own rules.
    Mesh(renew_mesh::MeshDataError),
    /// The post-processing chain refused its inputs or resources.
    Post(renew_post::PostError),
    /// A handle names nothing (never created, or destroyed); the string
    /// says which kind.
    InvalidHandle(&'static str),
    /// A mesh cannot be uploaded for a reason its own checks do not
    /// cover; the string says why.
    InvalidMesh(&'static str),
    /// A texture description is inconsistent; the string says how.
    InvalidTexture(&'static str),
    /// A skinned mesh or a draw's palette holds more joints than the
    /// renderer was created for.
    TooManyJoints {
        /// How many were asked for.
        found: u32,
        /// The renderer's limit.
        max: u32,
    },
    /// The output target's format differs from the one the renderer was
    /// created for.
    OutputFormat,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Device(error) => write!(f, "the device refused a resource or frame: {error}"),
            Self::Pipeline(error) => write!(f, "the device refused a pipeline or binding: {error}"),
            Self::Mesh(error) => write!(f, "the mesh cannot be drawn: {error}"),
            Self::Post(error) => write!(f, "the post-processing chain failed: {error}"),
            Self::InvalidHandle(kind) => write!(f, "the {kind} handle names nothing"),
            Self::InvalidMesh(why) => write!(f, "the mesh cannot be uploaded: {why}"),
            Self::InvalidTexture(why) => write!(f, "the texture description is invalid: {why}"),
            Self::TooManyJoints { found, max } => {
                write!(f, "{found} joints exceed the renderer's limit of {max}")
            }
            Self::OutputFormat => {
                f.write_str("the target's format is not the one the renderer was created for")
            }
        }
    }
}

impl std::error::Error for RenderError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Device(error) => Some(error),
            Self::Pipeline(error) => Some(error),
            Self::Mesh(error) => Some(error),
            Self::Post(error) => Some(error),
            _ => None,
        }
    }
}

impl From<renew_rhi::TargetError> for RenderError {
    fn from(error: renew_rhi::TargetError) -> Self {
        Self::Device(error)
    }
}

impl From<renew_rhi::PipelineError> for RenderError {
    fn from(error: renew_rhi::PipelineError) -> Self {
        Self::Pipeline(error)
    }
}

impl From<renew_post::PostError> for RenderError {
    fn from(error: renew_post::PostError) -> Self {
        Self::Post(error)
    }
}

impl From<renew_mesh::MeshDataError> for RenderError {
    fn from(error: renew_mesh::MeshDataError) -> Self {
        Self::Mesh(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn every_refusal_says_what_was_refused_and_keeps_its_cause() {
        let device: RenderError = renew_rhi::TargetError::Creation {
            call: "vkCreateImage",
            code: -2,
        }
        .into();
        let pipeline: RenderError = renew_rhi::PipelineError::Creation {
            call: "vkCreateGraphicsPipelines",
            code: -1,
        }
        .into();
        let mesh: RenderError = renew_mesh::MeshDataError::IndexCount(4).into();
        let post: RenderError = renew_post::PostError::NotBound.into();
        // A wrapped refusal names the step and carries the device's own words.
        for (error, opening, cause) in [
            (
                &device,
                "the device refused a resource or frame: ",
                "vkCreateImage",
            ),
            (
                &pipeline,
                "the device refused a pipeline or binding: ",
                "vkCreateGraphicsPipelines",
            ),
            (&mesh, "the mesh cannot be drawn: ", ""),
            (&post, "the post-processing chain failed: ", ""),
        ] {
            let text = error.to_string();
            assert!(text.starts_with(opening) && text.contains(cause), "{text}");
            let source = error.source().map(ToString::to_string);
            assert!(
                source.is_some_and(|source| text.ends_with(&source)),
                "{text}: the cause is reachable as its source"
            );
        }
        assert!(matches!(device, RenderError::Device(_)));
        assert!(matches!(pipeline, RenderError::Pipeline(_)));
        assert!(matches!(mesh, RenderError::Mesh(_)));
        assert!(matches!(post, RenderError::Post(_)));
        // The renderer's own refusals have no cause beneath them.
        for (error, text) in [
            (
                RenderError::InvalidHandle("material"),
                "the material handle names nothing",
            ),
            (
                RenderError::InvalidMesh("a vertex position is not a finite number"),
                "the mesh cannot be uploaded: a vertex position is not a finite number",
            ),
            (
                RenderError::InvalidTexture("a dimension is zero"),
                "the texture description is invalid: a dimension is zero",
            ),
            (
                RenderError::TooManyJoints {
                    found: 300,
                    max: 256,
                },
                "300 joints exceed the renderer's limit of 256",
            ),
            (
                RenderError::OutputFormat,
                "the target's format is not the one the renderer was created for",
            ),
        ] {
            assert_eq!(error.to_string(), text);
            assert!(error.source().is_none(), "{text}");
        }
    }
}
