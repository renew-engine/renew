#version 450
// Bloom and light streaks, first step: the exposed scene at half size,
// keeping only what is brighter than the threshold. The filter is thirteen taps arranged
// as five overlapping 2x2 boxes; each box is weighted by the inverse of
// its brightness, so one very bright pixel cannot dominate its
// neighbourhood and then flicker as it moves across the pixel grid.
#define GLOBALS_SET 2
#include "globals.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_exposure);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // metered exposure, threshold source (0 bloom, 1 streaks)
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

vec3 tap(vec2 uv, float exposure) {
    return min(sane_sample(u_scene, uv) * exposure, vec3(g.bloom.z));
}

vec4 box(vec3 a, vec3 b, vec3 c, vec3 d, float weight) {
    vec3 mean = (a + b + c + d) * 0.25;
    float w = weight / (1.0 + luminance(mean));
    return vec4(mean * w, w);
}

void main() {
    float exposure = v_pass0.x > 0.5 ? metered_exposure(u_exposure) : g.exposure.x;
    vec2 t = 1.0 / vec2(textureSize(u_scene, 0));
    vec3 a = tap(v_uv + t * vec2(-2.0, -2.0), exposure);
    vec3 b = tap(v_uv + t * vec2(0.0, -2.0), exposure);
    vec3 c = tap(v_uv + t * vec2(2.0, -2.0), exposure);
    vec3 d = tap(v_uv + t * vec2(-2.0, 0.0), exposure);
    vec3 e = tap(v_uv, exposure);
    vec3 f = tap(v_uv + t * vec2(2.0, 0.0), exposure);
    vec3 gg = tap(v_uv + t * vec2(-2.0, 2.0), exposure);
    vec3 h = tap(v_uv + t * vec2(0.0, 2.0), exposure);
    vec3 i = tap(v_uv + t * vec2(2.0, 2.0), exposure);
    vec3 j = tap(v_uv + t * vec2(-1.0, -1.0), exposure);
    vec3 k = tap(v_uv + t * vec2(1.0, -1.0), exposure);
    vec3 l = tap(v_uv + t * vec2(-1.0, 1.0), exposure);
    vec3 m = tap(v_uv + t * vec2(1.0, 1.0), exposure);

    vec4 sum = box(j, k, l, m, 0.5);
    sum += box(a, b, d, e, 0.125);
    sum += box(b, c, e, f, 0.125);
    sum += box(d, e, gg, h, 0.125);
    sum += box(e, f, h, i, 0.125);
    vec3 color = sum.rgb / max(sum.a, 1e-6);

    // Soft knee: a quadratic ramp replaces the hard corner at the
    // threshold, so light fades into bloom instead of switching on.
    vec2 limits = v_pass0.y > 0.5 ? g.streak.xy : g.bloom.xy;
    float brightness = max(color.r, max(color.g, color.b));
    float knee = limits.x * limits.y;
    float soft = clamp(brightness - limits.x + knee, 0.0, 2.0 * knee);
    soft = soft * soft / (4.0 * knee + 1e-5);
    float kept = max(soft, brightness - limits.x) / max(brightness, 1e-5);
    o_color = vec4(color * max(kept, 0.0), 1.0);
}
