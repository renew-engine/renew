#version 450
// Camera motion blur. Each pixel's position last frame is found by
// pushing its depth through this frame's inverse view-projection and
// last frame's view-projection; the scene is averaged along that path
// for the part of the frame the shutter was open.
#define GLOBALS_SET 2
#include "globals.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_depth);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec4 scene = vec4(sane_sample(u_scene, v_uv), 1.0);
    float depth = textureLod(u_depth, v_uv, 0.0).r;
    vec4 before = g.reprojection * vec4(v_uv * 2.0 - 1.0, depth, 1.0);
    if (before.w <= 1e-6) {
        o_color = scene;
        return;
    }
    vec2 travel = (v_uv - (before.xy / before.w * 0.5 + 0.5)) * g.motion.x;
    float aspect = g.screen.x * g.screen.w;
    // Length in picture heights, so the cap is the same in every direction.
    float len = length(travel * vec2(aspect, 1.0));
    if (len * float(textureSize(u_scene, 0).y) < 0.5) {
        o_color = scene;
        return;
    }
    travel *= min(1.0, g.motion.z / len);

    int samples = int(g.motion.y);
    float jitter = gradient_noise(gl_FragCoord.xy) - 0.5;
    vec3 sum = vec3(0.0);
    for (int i = 0; i < samples; i++) {
        float t = (float(i) + 0.5 + jitter) / float(samples) - 0.5;
        sum += sane_sample(u_scene, v_uv + travel * t);
    }
    o_color = vec4(sum / float(samples), 1.0);
}
