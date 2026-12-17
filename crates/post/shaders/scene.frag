#version 450
// The scene-referred composite: ambient occlusion multiplied into the
// scene, then fog laid over it by depth.
#define GLOBALS_SET 3
#include "globals.glsl"
#include "fog.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_depth);
SAMPLED(2, u_occlusion); // r occlusion (linear), g view distance (m)

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // occlusion bound, view (0 picture, 1 depth, 2 occlusion)
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

// Half-resolution occlusion enlarged to full size. Each of the four
// surrounding half-size texels counts by its bilinear weight and by how
// close its depth is to this pixel's, so a foreground edge keeps its own
// occlusion instead of borrowing the background's. The occlusion image
// carries each texel's view distance beside it, so this reads one image
// and runs no projection per tap.
float occlusion_at(vec2 uv, float z) {
    vec2 size = vec2(textureSize(u_occlusion, 0));
    vec2 position = uv * size - 0.5;
    vec2 base = floor(position);
    vec2 f = position - base;
    float sum = 0.0;
    float total = 0.0;
    for (int j = 0; j < 2; j++) {
        for (int i = 0; i < 2; i++) {
            ivec2 texel = clamp(ivec2(base) + ivec2(i, j), ivec2(0), ivec2(size) - 1);
            vec2 tap = texelFetch(u_occlusion, texel, 0).rg;
            float bilinear = (i == 0 ? 1.0 - f.x : f.x) * (j == 0 ? 1.0 - f.y : f.y);
            float w = (bilinear + 1e-3) / (1e-3 + abs(tap.y - z) / z);
            sum += tap.x * w;
            total += w;
        }
    }
    return sum / total;
}

void main() {
    vec3 color = sane_sample(u_scene, v_uv);
    float depth = textureLod(u_depth, v_uv, 0.0).r;
    float open = 1.0;
    if (v_pass0.x > 0.5 && !is_sky(depth)) {
        float z = -view_position(v_uv, depth).z;
        // The blurred linear estimate, shaped here: the power curve and
        // the fade with distance.
        open = pow(max(1.0 - occlusion_at(v_uv, z), 0.0), g.ao.w);
        open = mix(open, 1.0, smoothstep(g.ao_shape.z, g.ao_shape.w, z));
        color *= mix(g.ao_color.rgb, vec3(1.0), open);
    }
    if (v_pass0.y > 1.5) {
        o_color = vec4(vec3(open), 1.0);
        return;
    }
    if (v_pass0.y > 0.5) {
        // Distance as brightness, halving every ten metres.
        float z = -view_position(v_uv, depth).z;
        o_color = vec4(vec3(is_sky(depth) ? 0.0 : exp2(-z * 0.1)), 1.0);
        return;
    }
    vec4 fog = fog_for_pixel(v_uv, depth);
    color = mix(color, fog.rgb, fog.a);
    o_color = vec4(color, 1.0);
}
