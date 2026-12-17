#version 450
// One direction of the occlusion blur. A Gaussian whose taps are also
// weighted by how close their depth is to the centre's, so the noise of
// the spiral is smoothed along surfaces and occlusion does not leak
// across a silhouette onto whatever is behind it. Each texel carries its
// view distance in green, written by the occlusion pass, so a tap is one
// read of one image.
#define GLOBALS_SET 1
#include "globals.glsl"

SAMPLED(0, u_occlusion); // r occlusion (linear), g view distance (m)

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // direction in texels
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

void main() {
    const float weights[5] = float[5](0.2270270, 0.1945946, 0.1216216, 0.0540541, 0.0162162);
    ivec2 size = textureSize(u_occlusion, 0);
    ivec2 at = clamp(ivec2(gl_FragCoord.xy), ivec2(0), size - 1);
    vec2 centre_tap = texelFetch(u_occlusion, at, 0).rg;
    float centre = centre_tap.x;
    float z = centre_tap.y;
    if (z >= SKY_DISTANCE) {
        o_color = vec4(0.0, SKY_DISTANCE, 0.0, 1.0);
        return;
    }
    ivec2 direction = ivec2(v_pass0.xy);
    float sum = centre * weights[0];
    float total = weights[0];
    for (int i = 1; i < 5; i++) {
        for (int side = -1; side <= 1; side += 2) {
            vec2 tap = texelFetch(u_occlusion, clamp(at + direction * (i * side), ivec2(0), size - 1), 0).rg;
            float difference = (tap.y - z) / z * g.ao_shape.y * 4.0;
            float w = weights[i] * exp(-difference * difference);
            sum += tap.x * w;
            total += w;
        }
    }
    o_color = vec4(sum / total, z, 0.0, 1.0);
}
