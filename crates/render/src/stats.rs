//! Counters describing the last frame.

/// What one frame cost and what was left out of it, counted while it was
/// composed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Views rendered.
    pub views: u32,
    /// Views left out because their matrices or viewport are not finite
    /// or cannot be inverted.
    pub views_invalid: u32,
    /// Render passes submitted (shadow, prepass, scene, resolve, overlay).
    pub passes: u32,
    /// Mesh draws the caller submitted, counted per submesh.
    pub draws_submitted: u32,
    /// Draws skipped because their mesh, submesh or material does not
    /// exist, or because their transform or bounds are not finite.
    pub draws_invalid: u32,
    /// Skinned draws whose joint palette was too short for the mesh or
    /// reached past the frame's joints; they are drawn in the bind pose.
    pub draws_unposed: u32,
    /// View-and-draw pairs rejected by layers or the view volume.
    pub draws_culled: u32,
    /// Draw calls the renderer issued outside shadow passes: mesh batches
    /// after instancing, outline hulls, sky and clear draws, line and
    /// billboard batches, and resolves. Extension draws and the post
    /// chain's own are not included.
    pub draw_calls: u32,
    /// Mesh instances drawn into scene passes.
    pub instances: u32,
    /// Triangles drawn into scene passes.
    pub triangles: u64,
    /// Draw calls issued into shadow passes.
    pub shadow_draw_calls: u32,
    /// Sun shadow cascades rendered, over all views.
    pub shadow_cascades: u32,
    /// Point and spot lights the caller submitted.
    pub lights_submitted: u32,
    /// Lights left out because their position, direction or range is not
    /// finite. A light whose finite range is zero or less is left out
    /// without being counted here: it lights nothing.
    pub lights_invalid: u32,
    /// Lights reaching at least one cluster cell, summed over views.
    pub lights_visible: u32,
    /// Point and spot lights given shadow maps, summed over views.
    pub local_shadows: u32,
    /// Debug line segments submitted.
    pub debug_lines: u32,
    /// Billboards submitted.
    pub billboards: u32,
    /// Billboards and debug lines left out because a position, size or
    /// colour is not finite.
    pub overlays_invalid: u32,
    /// Parameters (of lights, the sun, the environment, views, draws and
    /// materials) that were not finite or lay outside their range and
    /// were replaced by a safe value.
    pub values_sanitized: u32,
    /// Draws contributed by extensions.
    pub extension_draws: u32,
    /// Bytes written into per-frame buffers this frame.
    pub bytes_uploaded: u64,
}
