#version 450
// Exposure metering, second step: 64 by 64 down to 8 by 8. Each output
// pixel covers an 8x8 block; sixteen taps placed on the corners between
// texels average four texels each, so every texel counts exactly once.
#define GLOBALS_SET 1
#include "globals.glsl"

SAMPLED(0, u_luma);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    const float texel = 1.0 / 64.0;
    vec2 sum = vec2(0.0);
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            vec2 uv = v_uv + (vec2(x, y) * 2.0 - 3.0) * texel;
            sum += textureLod(u_luma, uv, 0.0).rg;
        }
    }
    o_color = vec4(pack16(unpack16(sum / 16.0)), 0.0, 1.0);
}
