//! Per-domain error enums, hand-written. Callers match variants; the
//! carried raw codes are diagnostic context only.

#![deny(unsafe_code)]

use std::fmt;

/// Why a device could not be created or has stopped working.
#[derive(Debug)]
#[non_exhaustive]
pub enum DeviceError {
    /// No Vulkan runtime is loadable here — the graceful-skip seam for
    /// machines without a GPU stack (mirrors the window seam's
    /// loop-unavailable case).
    LoaderUnavailable {
        message: String,
    },
    /// [`super::Validation::Required`] was requested and the validation
    /// layer is not installed.
    ValidationUnavailable,
    /// No adapter satisfies the stated requirement.
    NoSuitableAdapter {
        requirement: &'static str,
    },
    /// A creation call failed; `call` names it, `code` is the raw
    /// driver result for diagnostics.
    Creation {
        call: &'static str,
        code: i32,
    },
    OutOfHostMemory {
        call: &'static str,
    },
    /// The device was lost; every later operation on it returns this
    /// until it is dropped and recreated.
    DeviceLost,
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoaderUnavailable { message } => {
                write!(f, "no usable GPU runtime: {message}")
            }
            Self::ValidationUnavailable => {
                write!(f, "validation was required but the layer is not installed")
            }
            Self::NoSuitableAdapter { requirement } => {
                write!(f, "no adapter satisfies: {requirement}")
            }
            Self::Creation { call, code } => write!(f, "{call} failed (code {code})"),
            Self::OutOfHostMemory { call } => write!(f, "{call}: out of host memory"),
            Self::DeviceLost => write!(f, "device lost"),
        }
    }
}

impl std::error::Error for DeviceError {}

/// Why a render target failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum TargetError {
    /// Creating the presentation surface failed.
    SurfaceCreation {
        code: i32,
    },
    /// Presentation to this surface is unsupported; `reason` names the
    /// specific check that failed — an explicit v0 limitation surfaced
    /// honestly and diagnosably.
    PresentUnsupported {
        reason: &'static str,
    },
    Creation {
        call: &'static str,
        code: i32,
    },
    /// A fence wait exceeded the watchdog — a hang made diagnosable.
    Timeout {
        call: &'static str,
    },
    OutOfDeviceMemory {
        call: &'static str,
    },
    /// A pass, or a depth render image's creation, asked for depth on
    /// an adapter that offers no format in the chain — the environment
    /// declined, not the caller, so this is a result rather than an
    /// assertion. Depth-free rendering on the same target keeps
    /// working.
    DepthUnsupported {
        /// The refused format chain, for the diagnostic.
        chain: &'static str,
    },
    DeviceLost,
    /// The adapter cannot create an image of this format for the use
    /// asked of it (sampling, rendering, or block compression).
    FormatUnsupported {
        /// The refused format's name.
        format: &'static str,
    },
    /// The request is outside what the adapter (or this crate) offers;
    /// `what` names the limit.
    Unsupported {
        /// The limit that was exceeded, for the diagnostic.
        what: &'static str,
    },
    /// A general frame broke one of its contracts. It was refused whole,
    /// before anything was written or sent to the GPU, so the target and
    /// everything the frame names are as they were.
    InvalidFrame {
        /// The rule the frame broke.
        reason: &'static str,
    },
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SurfaceCreation { code } => write!(f, "surface creation failed (code {code})"),
            Self::PresentUnsupported { reason } => {
                write!(f, "cannot present to this surface: {reason}")
            }
            Self::Creation { call, code } => write!(f, "{call} failed (code {code})"),
            Self::Timeout { call } => write!(f, "{call} timed out"),
            Self::OutOfDeviceMemory { call } => write!(f, "{call}: out of device memory"),
            Self::DepthUnsupported { chain } => {
                write!(
                    f,
                    "the adapter offers no depth format in the chain ({chain})"
                )
            }
            Self::DeviceLost => write!(f, "device lost"),
            Self::FormatUnsupported { format } => {
                write!(f, "the adapter cannot create a {format} image for this use")
            }
            Self::Unsupported { what } => write!(f, "unsupported: {what}"),
            Self::InvalidFrame { reason } => write!(f, "frame refused: {reason}"),
        }
    }
}

impl std::error::Error for TargetError {}

/// Why a pipeline — or the sampler or binding a draw samples
/// through — could not be built.
#[derive(Debug)]
#[non_exhaustive]
pub enum PipelineError {
    /// The provided bytes are not structurally plausible SPIR-V;
    /// `reason` names the specific check.
    InvalidSpirv {
        stage: &'static str,
        reason: &'static str,
    },
    /// Depth state was requested on an adapter that offers no depth
    /// format in the chain — the environment declined, not the caller.
    DepthUnsupported {
        /// The refused format chain, for the diagnostic.
        chain: &'static str,
    },
    Creation {
        call: &'static str,
        code: i32,
    },
    /// The description asks for something the adapter (or this crate)
    /// does not offer; `what` names it.
    Unsupported {
        /// What was refused, for the diagnostic.
        what: &'static str,
    },
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpirv { stage, reason } => {
                write!(f, "{stage} shader bytes rejected: {reason}")
            }
            Self::DepthUnsupported { chain } => {
                write!(
                    f,
                    "the adapter offers no depth format in the chain ({chain})"
                )
            }
            Self::Creation { call, code } => write!(f, "{call} failed (code {code})"),
            Self::Unsupported { what } => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for PipelineError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_displays_its_context() {
        let cases: Vec<(String, &str)> = vec![
            (
                DeviceError::LoaderUnavailable {
                    message: "no icd".to_string(),
                }
                .to_string(),
                "no icd",
            ),
            (DeviceError::ValidationUnavailable.to_string(), "required"),
            (
                DeviceError::NoSuitableAdapter {
                    requirement: "graphics queue",
                }
                .to_string(),
                "graphics queue",
            ),
            (
                DeviceError::Creation {
                    call: "vkCreateInstance",
                    code: -1,
                }
                .to_string(),
                "vkCreateInstance",
            ),
            (
                DeviceError::OutOfHostMemory {
                    call: "vkCreateDevice",
                }
                .to_string(),
                "vkCreateDevice",
            ),
            (DeviceError::DeviceLost.to_string(), "lost"),
            (TargetError::SurfaceCreation { code: -9 }.to_string(), "-9"),
            (
                TargetError::PresentUnsupported {
                    reason: "no swapchain extension",
                }
                .to_string(),
                "no swapchain extension",
            ),
            (
                TargetError::Creation {
                    call: "vkCreateSwapchainKHR",
                    code: -3,
                }
                .to_string(),
                "vkCreateSwapchainKHR",
            ),
            (
                TargetError::Timeout {
                    call: "vkWaitForFences",
                }
                .to_string(),
                "timed out",
            ),
            (
                TargetError::OutOfDeviceMemory {
                    call: "vkAllocateMemory",
                }
                .to_string(),
                "out of device memory",
            ),
            (
                TargetError::DepthUnsupported {
                    chain: "D32_SFLOAT, D24_UNORM_S8_UINT",
                }
                .to_string(),
                "D32_SFLOAT",
            ),
            (
                PipelineError::DepthUnsupported {
                    chain: "D32_SFLOAT, D24_UNORM_S8_UINT",
                }
                .to_string(),
                "D24_UNORM_S8_UINT",
            ),
            (TargetError::DeviceLost.to_string(), "device lost"),
            (
                PipelineError::InvalidSpirv {
                    stage: "vertex",
                    reason: "bad magic",
                }
                .to_string(),
                "bad magic",
            ),
            (
                PipelineError::Creation {
                    call: "vkCreateGraphicsPipelines",
                    code: -2,
                }
                .to_string(),
                "-2",
            ),
        ];
        for (text, needle) in cases {
            assert!(text.contains(needle), "`{text}` missing `{needle}`");
        }
    }

    #[test]
    fn refusals_say_what_was_refused() {
        let cases: Vec<(String, &str)> = vec![
            (
                TargetError::FormatUnsupported { format: "Bc7Srgb" }.to_string(),
                "cannot create a Bc7Srgb image",
            ),
            (
                TargetError::Unsupported {
                    what: "4x multisampling",
                }
                .to_string(),
                "unsupported: 4x multisampling",
            ),
            (
                TargetError::InvalidFrame {
                    reason: "a pass needs at least one target",
                }
                .to_string(),
                "frame refused: a pass needs at least one target",
            ),
            (
                PipelineError::Unsupported {
                    what: "depth clamp",
                }
                .to_string(),
                "unsupported: depth clamp",
            ),
        ];
        for (text, needle) in cases {
            assert!(text.contains(needle), "`{text}` missing `{needle}`");
        }
    }
}
