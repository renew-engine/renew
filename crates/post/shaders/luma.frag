#version 450
// Exposure metering, first step: the scene's log luminance at 64 by 64.
// Each output pixel averages a grid of filtered taps over the block of
// scene it covers, one tap per two by two scene pixels up to a 16x16 grid,
// so up to a 2048-line scene every pixel is metered and small bright
// detail cannot flicker the exposure by falling between taps. The average
// is taken in log space so a few very bright pixels do not decide the
// exposure of a dark room.
#define GLOBALS_SET 1
#include "globals.glsl"

SAMPLED(0, u_scene);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    const float cell = 1.0 / 64.0;
    vec2 cell_pixels = vec2(textureSize(u_scene, 0)) * cell;
    ivec2 taps = ivec2(clamp(ceil(cell_pixels * 0.5), vec2(1.0), vec2(16.0)));
    float sum = 0.0;
    for (int y = 0; y < taps.y; y++) {
        for (int x = 0; x < taps.x; x++) {
            vec2 uv = v_uv + ((vec2(x, y) + 0.5) / vec2(taps) - 0.5) * cell;
            float value = luminance(sane_sample(u_scene, uv));
            sum += log2(max(value, 1.5e-5));
        }
    }
    // Sixteen stops either side of one, packed into two channels.
    float stops = sum / float(taps.x * taps.y);
    o_color = vec4(pack16(stops / 32.0 + 0.5), 0.0, 1.0);
}
