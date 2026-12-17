#version 450
// Bloom, going down: each level is the one above at half size, through
// the same thirteen-tap filter as the prefilter. The overlapping boxes
// make it a smooth low-pass, so a small bright shape stays round and
// steady instead of pulsing as it crosses texels.
#define GLOBALS_SET 1
#include "globals.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 t = 1.0 / vec2(textureSize(u_source, 0));
    vec3 a = textureLod(u_source, v_uv + t * vec2(-2.0, -2.0), 0.0).rgb;
    vec3 b = textureLod(u_source, v_uv + t * vec2(0.0, -2.0), 0.0).rgb;
    vec3 c = textureLod(u_source, v_uv + t * vec2(2.0, -2.0), 0.0).rgb;
    vec3 d = textureLod(u_source, v_uv + t * vec2(-2.0, 0.0), 0.0).rgb;
    vec3 e = textureLod(u_source, v_uv, 0.0).rgb;
    vec3 f = textureLod(u_source, v_uv + t * vec2(2.0, 0.0), 0.0).rgb;
    vec3 gg = textureLod(u_source, v_uv + t * vec2(-2.0, 2.0), 0.0).rgb;
    vec3 h = textureLod(u_source, v_uv + t * vec2(0.0, 2.0), 0.0).rgb;
    vec3 i = textureLod(u_source, v_uv + t * vec2(2.0, 2.0), 0.0).rgb;
    vec3 j = textureLod(u_source, v_uv + t * vec2(-1.0, -1.0), 0.0).rgb;
    vec3 k = textureLod(u_source, v_uv + t * vec2(1.0, -1.0), 0.0).rgb;
    vec3 l = textureLod(u_source, v_uv + t * vec2(-1.0, 1.0), 0.0).rgb;
    vec3 m = textureLod(u_source, v_uv + t * vec2(1.0, 1.0), 0.0).rgb;

    vec3 color = (j + k + l + m) * 0.125;
    color += (a + c + gg + i) * 0.03125;
    color += (b + d + f + h) * 0.0625;
    color += e * 0.125;
    o_color = vec4(color, 1.0);
}
