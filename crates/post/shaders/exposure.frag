#version 450
// Exposure metering, last step: one 32-bit float pixel holding this
// frame's exposure in stops, so an adaptation step of any size survives
// from frame to frame. The metered value places the scene's average luminance at
// middle grey; the exposure then moves toward it from last frame's at a
// rate that differs for brightening and darkening scenes, as an eye's
// does.
#define GLOBALS_SET 2
#include "globals.glsl"

SAMPLED(0, u_luma);
SAMPLED(1, u_previous);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // history readable
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

void main() {
    float sum = 0.0;
    float weights = 0.0;
    for (int y = 0; y < 8; y++) {
        for (int x = 0; x < 8; x++) {
            vec2 p = (vec2(x, y) + 0.5) / 8.0 - 0.5;
            float w = g.exposure_adapt.z > 0.5 ? exp(-dot(p, p) * 10.0) : 1.0;
            sum += w * unpack16(texelFetch(u_luma, ivec2(x, y), 0).rg);
            weights += w;
        }
    }
    float scene_stops = (sum / weights - 0.5) * 32.0;
    float wanted = log2(0.18) - scene_stops + g.exposure.w;
    wanted = clamp(wanted, g.exposure.y, g.exposure.z);

    float stops = wanted;
    if (v_pass0.x > 0.5) {
        float before = clamp(texelFetch(u_previous, ivec2(0), 0).r, g.exposure.y, g.exposure.z);
        // A lower exposure is wanted when the scene got brighter.
        float rate = wanted < before ? g.exposure_adapt.x : g.exposure_adapt.y;
        stops = mix(before, wanted, rate);
    }
    o_color = vec4(stops, 0.0, 0.0, 1.0);
}
