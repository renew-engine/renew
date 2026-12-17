#version 450
// Light streaks: bright light drawn out along one screen direction, the
// way an anamorphic lens streaks a lamp or a wet road smears it toward
// the viewer. Three passes of the same short directional blur, each
// with four times the reach of the one before, give a long smooth
// streak from a handful of taps. The last pass tints the result and
// lays it over the bloom.
#define GLOBALS_SET 2
#include "globals.glsl"

SAMPLED(0, u_source);
SAMPLED(1, u_bloom);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // reach multiplier, last pass, bloom present
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 step_uv = g.streak_dir.xy * g.streak.z * v_pass0.x / vec2(textureSize(u_source, 0));
    int first = g.streak.w > 0.5 ? -7 : 0;
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int k = first; k <= 7; k++) {
        // Light travels along the direction, so a pixel gathers from
        // behind itself.
        float w = exp2(-abs(float(k)) * 0.3);
        sum += textureLod(u_source, v_uv - step_uv * float(k), 0.0).rgb * w;
        total += w;
    }
    vec3 streak = sum / total;
    if (v_pass0.y > 0.5) {
        streak *= g.streak_tint.rgb;
        if (v_pass0.z > 0.5) {
            streak += textureLod(u_bloom, v_uv, 0.0).rgb;
        }
    }
    o_color = vec4(streak, 1.0);
}
