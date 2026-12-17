//! What can go wrong building or feeding the chain.

use std::fmt;

use renew_rhi::{Format, PipelineError, TargetError};

use crate::lut::CubeError;

/// A failure of the post-processing stack.
#[derive(Debug)]
#[non_exhaustive]
pub enum PostError {
    /// Creating an image, buffer or texture was refused by the device.
    Target(TargetError),
    /// Creating a pipeline, sampler or binding was refused by the device.
    Pipeline(PipelineError),
    /// The stack was asked to prepare a frame before any scene images
    /// were bound.
    NotBound,
    /// An input image is of the wrong kind: scene colour and normals are
    /// colour images, scene depth is a depth image.
    WrongInputKind(&'static str),
    /// The output extent has a zero side.
    EmptyOutput,
    /// A LUT file could not be read.
    Lut(CubeError),
    /// [`PostDesc::scene_format`](crate::PostDesc::scene_format) names a
    /// format the chain cannot render scene light into: one without
    /// three colour channels, or one this adapter cannot render to.
    SceneFormat(Format),
}

impl fmt::Display for PostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Target(error) => write!(f, "post-processing resource creation failed: {error}"),
            Self::Pipeline(error) => write!(f, "post-processing pipeline creation failed: {error}"),
            Self::NotBound => f.write_str("no scene images are bound to the post-processing stack"),
            Self::WrongInputKind(which) => {
                write!(f, "the {which} input is a render image of the wrong kind")
            }
            Self::EmptyOutput => f.write_str("the output extent has a zero side"),
            Self::Lut(error) => write!(f, "the LUT could not be read: {error}"),
            Self::SceneFormat(format) => write!(
                f,
                "{format:?} cannot hold the chain's scene light: it needs three colour channels and to be renderable"
            ),
        }
    }
}

impl std::error::Error for PostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Target(error) => Some(error),
            Self::Pipeline(error) => Some(error),
            Self::Lut(error) => Some(error),
            Self::NotBound | Self::WrongInputKind(_) | Self::EmptyOutput | Self::SceneFormat(_) => {
                None
            }
        }
    }
}

impl From<TargetError> for PostError {
    fn from(error: TargetError) -> Self {
        Self::Target(error)
    }
}

impl From<PipelineError> for PostError {
    fn from(error: PipelineError) -> Self {
        Self::Pipeline(error)
    }
}

impl From<CubeError> for PostError {
    fn from(error: CubeError) -> Self {
        Self::Lut(error)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn every_error_names_what_failed_and_keeps_its_cause() {
        let target = PostError::from(TargetError::OutOfDeviceMemory {
            call: "vkAllocateMemory",
        });
        assert!(matches!(target, PostError::Target(_)));
        assert_eq!(
            target.to_string(),
            "post-processing resource creation failed: vkAllocateMemory: out of device memory"
        );
        assert!(target.source().is_some());

        let pipeline = PostError::from(PipelineError::Unsupported { what: "a blend" });
        assert!(matches!(pipeline, PostError::Pipeline(_)));
        assert!(
            pipeline
                .to_string()
                .starts_with("post-processing pipeline creation failed: "),
            "{pipeline}"
        );
        assert!(pipeline.source().is_some());

        let lut = PostError::from(CubeError::BadLine(3));
        assert!(matches!(lut, PostError::Lut(CubeError::BadLine(3))));
        assert_eq!(
            lut.to_string(),
            "the LUT could not be read: line 3 is not a keyword or an entry"
        );
        assert_eq!(
            lut.source().map(ToString::to_string).as_deref(),
            Some("line 3 is not a keyword or an entry")
        );

        for (error, text) in [
            (
                PostError::NotBound,
                "no scene images are bound to the post-processing stack",
            ),
            (
                PostError::WrongInputKind("depth"),
                "the depth input is a render image of the wrong kind",
            ),
            (PostError::EmptyOutput, "the output extent has a zero side"),
            (
                PostError::SceneFormat(Format::R16Float),
                "R16Float cannot hold the chain's scene light: it needs three colour channels and to be renderable",
            ),
        ] {
            assert_eq!(error.to_string(), text);
            assert!(error.source().is_none(), "{error}");
        }
    }
}
