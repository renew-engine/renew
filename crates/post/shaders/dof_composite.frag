#version 450
// Depth of field, last step: the blurred half-size image laid over the
// sharp scene. A pixel takes the blur by how far behind focus it is, or
// by how much blurred foreground covers it, whichever is more; a pixel
// in focus with nothing in front of it keeps the full-resolution scene.
#define GLOBALS_SET 3
#include "globals.glsl"
#include "dof.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_depth);
SAMPLED(2, u_blurred);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec3 scene = sane_sample(u_scene, v_uv);
    vec4 blurred = textureLod(u_blurred, v_uv, 0.0);
    float coc = coc_at(v_uv, textureLod(u_depth, v_uv, 0.0).r);
    // A ramp, not a switch, from a quarter of a half-resolution texel:
    // as the largest blur shrinks toward nothing the blurred image fades
    // out with it.
    float behind = smoothstep(0.25, 1.0, coc);
    float amount = behind + blurred.a - behind * blurred.a;
    o_color = vec4(mix(scene, blurred.rgb, amount), 1.0);
}
