#version 450
// Bloom, coming back up: the coarser level is enlarged through a 3x3
// tent (which hides the pixel grid of the small image) and blended with
// the down-sampled level of this size. Scatter is that blend: how much
// of the wide glow each level keeps. The last step applies tint,
// intensity and the lens-dirt mask.
#define GLOBALS_SET 3
#include "globals.glsl"

SAMPLED(0, u_coarse);
SAMPLED(1, u_level);
SAMPLED(2, u_dirt);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // last step
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 t = 1.0 / vec2(textureSize(u_coarse, 0));
    vec3 wide = textureLod(u_coarse, v_uv, 0.0).rgb * 4.0;
    wide += textureLod(u_coarse, v_uv + t * vec2(-1.0, 0.0), 0.0).rgb * 2.0;
    wide += textureLod(u_coarse, v_uv + t * vec2(1.0, 0.0), 0.0).rgb * 2.0;
    wide += textureLod(u_coarse, v_uv + t * vec2(0.0, -1.0), 0.0).rgb * 2.0;
    wide += textureLod(u_coarse, v_uv + t * vec2(0.0, 1.0), 0.0).rgb * 2.0;
    wide += textureLod(u_coarse, v_uv + t * vec2(-1.0, -1.0), 0.0).rgb;
    wide += textureLod(u_coarse, v_uv + t * vec2(1.0, -1.0), 0.0).rgb;
    wide += textureLod(u_coarse, v_uv + t * vec2(-1.0, 1.0), 0.0).rgb;
    wide += textureLod(u_coarse, v_uv + t * vec2(1.0, 1.0), 0.0).rgb;
    wide *= 1.0 / 16.0;

    // The coarsest level fades in as the scene height grows toward the
    // next doubling (`v_pass0.y`, 1 everywhere else).
    vec3 level = textureLod(u_level, v_uv, 0.0).rgb;
    vec3 color = mix(level, wide, g.bloom.w * v_pass0.y);
    if (v_pass0.x > 0.5) {
        vec3 dirt = textureLod(u_dirt, v_uv, 0.0).rgb;
        color = color * g.bloom_tint.rgb + color * dirt * g.bloom_tint.a;
    }
    o_color = vec4(color, 1.0);
}
