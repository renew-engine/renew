#version 450
// Contrast-adaptive sharpening. The sharpening weight of each pixel is
// derived from the headroom its 3x3 neighbourhood leaves before
// clipping: flat, soft areas get the most, edges that are already
// hard get almost none, so detail comes up without halos or amplified
// aliasing.
#define GLOBALS_SET 1
#include "globals.glsl"
#include "finish.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // last pass
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 t = 1.0 / vec2(textureSize(u_source, 0));
    vec3 a = textureLod(u_source, v_uv + t * vec2(-1.0, -1.0), 0.0).rgb;
    vec3 b = textureLod(u_source, v_uv + t * vec2(0.0, -1.0), 0.0).rgb;
    vec3 c = textureLod(u_source, v_uv + t * vec2(1.0, -1.0), 0.0).rgb;
    vec3 d = textureLod(u_source, v_uv + t * vec2(-1.0, 0.0), 0.0).rgb;
    vec3 e = textureLod(u_source, v_uv, 0.0).rgb;
    vec3 f = textureLod(u_source, v_uv + t * vec2(1.0, 0.0), 0.0).rgb;
    vec3 gg = textureLod(u_source, v_uv + t * vec2(-1.0, 1.0), 0.0).rgb;
    vec3 h = textureLod(u_source, v_uv + t * vec2(0.0, 1.0), 0.0).rgb;
    vec3 i = textureLod(u_source, v_uv + t * vec2(1.0, 1.0), 0.0).rgb;

    // Extremes of the cross, and again with the corners, summed: the
    // corners count half as much as the cross.
    vec3 low = min(min(min(d, e), min(f, b)), h);
    low += min(low, min(min(a, c), min(gg, i)));
    vec3 high = max(max(max(d, e), max(f, b)), h);
    high += max(high, max(max(a, c), max(gg, i)));

    vec3 headroom = clamp(min(low, 2.0 - high) / max(high, 1e-5), 0.0, 1.0);
    vec3 weight = sqrt(headroom) * (-1.0 / mix(8.0, 5.0, g.sharpen.x));
    vec3 sharpened = ((b + d + f + h) * weight + e) / (1.0 + 4.0 * weight);
    o_color = chain_output(clamp(sharpened, 0.0, 1.0), v_pass0.x > 0.5, gl_FragCoord.xy);
}
