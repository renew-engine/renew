#version 450
// Depth-tested billboards in the scene target, under the scene's fog.
#include "common.glsl"
#include "lighting.glsl"

layout(set = 1, binding = 0) uniform sampler2D image;

layout(location = 0) in vec4 v_color;
layout(location = 1) in vec2 v_uv;
layout(location = 2) in vec3 v_world;
layout(location = 0) out vec4 out_color;

void main() {
    PassData pass = passes[push.pass_index];
    Globals g = globals[uint(pass.params.y + 0.5)];
    vec4 texel = texture(image, v_uv) * v_color;
    if (!(texel.a >= 1.0 / 255.0)) {
        discard;
    }
    bool additive = (push.draw_flags & 1u) != 0u;
    vec3 to_point = v_world - pass.camera_position.xyz;
    float distance = length(to_point);
    vec3 direction = pass.camera_forward.w > 0.5 ? to_point / max(distance, 1.0e-6) : pass.camera_forward.xyz;
    vec4 fog = fog_between(g, pass.camera_position.xyz, direction, distance);
    vec3 color = additive ? texel.rgb * (1.0 - fog.a) : mix(texel.rgb, fog.rgb, fog.a);
    float alpha = clamp(texel.a, 0.0, 1.0);
    // z selects additive compositing: colour is added and coverage is not.
    out_color = vec4(finite_color(color) * alpha, additive ? 0.0 : alpha);
}
