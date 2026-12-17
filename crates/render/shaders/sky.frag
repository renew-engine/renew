#version 450
// The sky: drawn where nothing nearer was, after the opaque surfaces.
#include "common.glsl"
#include "lighting.glsl"

layout(location = 0) in vec2 v_ndc;
layout(location = 0) out vec4 out_color;

void main() {
    PassData pass = passes[push.pass_index];
    Globals g = globals[uint(pass.params.y + 0.5)];
    vec4 far_point = pass.inverse_view_projection * vec4(v_ndc, 0.25, 1.0);
    vec4 near_point = pass.inverse_view_projection * vec4(v_ndc, 1.0, 1.0);
    vec3 direction = safe_normalize(far_point.xyz / far_point.w - near_point.xyz / near_point.w, pass.camera_forward.xyz);
    vec3 color = sky_color(g, direction, 0.0, true);
    if (g.fog_sun.a > 0.5) {
        // Fog on the sky thickens towards the horizon, where the path
        // through the air is longest.
        vec4 fog = fog_between(g, pass.camera_position.xyz, direction, g.fog_params.z > 0.0 ? g.fog_params.z : 1000.0);
        float horizon = 1.0 - clamp(direction.y * 4.0, 0.0, 1.0);
        color = mix(color, fog.rgb, fog.a * horizon);
    }
    // A view that starts from a colour starts from that colour's alpha
    // too (premultiplied, like everything in the scene target); a sky
    // is opaque.
    float coverage = uint(g.sky_zenith.a + 0.5) == 0u ? clamp(g.sky_horizon.a, 0.0, 1.0) : 1.0;
    out_color = vec4(finite_color(color) * coverage, coverage);
}
