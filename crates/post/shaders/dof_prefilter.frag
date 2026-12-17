#version 450
// Depth of field, first step: the scene at half size with each pixel's
// blur radius beside it. The four source pixels are weighted by their
// own blur and against their brightness, so a sharp pixel does not leak
// into a blurred neighbourhood and a single bright pixel does not
// flicker; the radius kept is the largest of the four.
#define GLOBALS_SET 2
#include "globals.glsl"
#include "dof.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_depth);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 t = 0.5 / vec2(textureSize(u_scene, 0));
    vec3 sum = vec3(0.0);
    float total = 0.0;
    float low = 1.0e9;
    float high = -1.0e9;
    for (int j = -1; j <= 1; j += 2) {
        for (int i = -1; i <= 1; i += 2) {
            vec2 uv = v_uv + t * vec2(i, j);
            vec3 c = sane_sample(u_scene, uv);
            float coc = coc_at(uv, textureLod(u_depth, uv, 0.0).r);
            float w = (abs(coc) + 1e-3) / (1.0 + max(c.r, max(c.g, c.b)));
            sum += c * w;
            total += w;
            low = min(low, coc);
            high = max(high, coc);
        }
    }
    float coc = -low > high ? low : high;
    o_color = vec4(sum / total, coc_encode(coc));
}
