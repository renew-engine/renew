//! What the crate's own GPU tests share: a device when the machine has
//! one, and the rule for when it may not.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers: a target that cannot be made is a failure"
)]

use renew_rhi::{Device, Extent, Format};

use crate::error::AppError;
use crate::gpu::{Gpu, Target};

/// The device, or `None` where there is no Vulkan. A lane that sets
/// `RENEW_FRAME_STRICT` requires one: there, its absence is a failure.
fn admit(outcome: Result<Device, AppError>, strict: bool) -> Option<Device> {
    outcome
        .map_err(|error| assert!(!strict, "no GPU on a lane that requires one: {error}"))
        .ok()
}

/// Run `body` with a device, or not at all where there is none.
pub(crate) fn with_device(body: impl FnOnce(Device)) {
    let strict = std::env::var_os("RENEW_FRAME_STRICT").is_some();
    let () = admit(crate::capture::device("test", false), strict).map_or((), body);
}

/// Run `body` with a device and an offscreen target of `width` x `height`.
pub(crate) fn with_gpu(width: u32, height: u32, clear: [f32; 4], body: impl FnOnce(Gpu)) {
    with_device(|device| {
        let extent = Extent { width, height };
        let target = device
            .create_offscreen_target_with(extent, Format::Rgba8Srgb)
            .unwrap();
        body(Gpu::new(device, Target::Offscreen(target), clear));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_device_is_skipped_unless_the_lane_requires_one() {
        assert!(admit(Err(AppError::msg("no vulkan")), false).is_none());
        let refused = std::panic::catch_unwind(|| admit(Err(AppError::msg("no vulkan")), true));
        assert!(refused.is_err(), "a strict lane fails without a GPU");
    }
}
