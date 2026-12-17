#version 450
// Fast approximate anti-aliasing, the quality variant of version 3.11.
//
// A pixel with enough local contrast is on an edge. The edge's
// orientation is taken from the 3x3 neighbourhood, then the shader walks
// along the edge in both directions until the contrast ends; how far the
// pixel sits from the nearer end says how much of the neighbour across
// the edge it should take, which is done with one filtered tap. Pixels
// that are isolated speckles are softened by a separate sub-pixel term.
// Luma is read from alpha, where the tone-mapping pass left it.
#define GLOBALS_SET 1
#include "globals.glsl"
#include "finish.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // last pass
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

const int STEPS = 12;
const float STRIDE[STEPS] = float[STEPS](1.0, 1.0, 1.0, 1.0, 1.0, 1.5, 2.0, 2.0, 2.0, 2.0, 4.0, 8.0);

float luma_at(vec2 uv) {
    return textureLod(u_source, uv, 0.0).a;
}

vec3 resolve(vec2 uv) {
    vec2 texel = 1.0 / vec2(textureSize(u_source, 0));
    vec4 centre = textureLod(u_source, uv, 0.0);
    float m = centre.a;
    float n = luma_at(uv + vec2(0.0, -texel.y));
    float s = luma_at(uv + vec2(0.0, texel.y));
    float w = luma_at(uv + vec2(-texel.x, 0.0));
    float e = luma_at(uv + vec2(texel.x, 0.0));

    float highest = max(m, max(max(n, s), max(w, e)));
    float lowest = min(m, min(min(n, s), min(w, e)));
    float range = highest - lowest;
    if (range < max(g.fxaa.z, highest * g.fxaa.y)) {
        return centre.rgb;
    }

    float nw = luma_at(uv + vec2(-texel.x, -texel.y));
    float ne = luma_at(uv + vec2(texel.x, -texel.y));
    float sw = luma_at(uv + vec2(-texel.x, texel.y));
    float se = luma_at(uv + vec2(texel.x, texel.y));

    float horizontal = abs(nw + sw - 2.0 * w) + 2.0 * abs(n + s - 2.0 * m) + abs(ne + se - 2.0 * e);
    float vertical = abs(nw + ne - 2.0 * n) + 2.0 * abs(w + e - 2.0 * m) + abs(sw + se - 2.0 * s);
    bool is_horizontal = horizontal >= vertical;

    // The two neighbours across the edge, and which side is steeper.
    float before = is_horizontal ? n : w;
    float after = is_horizontal ? s : e;
    float gradient_before = abs(before - m);
    float gradient_after = abs(after - m);
    bool steeper_before = gradient_before >= gradient_after;
    float gradient = 0.25 * max(gradient_before, gradient_after);
    float across = is_horizontal ? texel.y : texel.x;
    float edge_luma;
    if (steeper_before) {
        across = -across;
        edge_luma = 0.5 * (before + m);
    } else {
        edge_luma = 0.5 * (after + m);
    }

    // Walk along the edge from a point half a pixel onto it.
    vec2 start = uv;
    if (is_horizontal) {
        start.y += across * 0.5;
    } else {
        start.x += across * 0.5;
    }
    vec2 along = is_horizontal ? vec2(texel.x, 0.0) : vec2(0.0, texel.y);
    vec2 back = start - along * STRIDE[0];
    vec2 forth = start + along * STRIDE[0];
    float end_back = luma_at(back) - edge_luma;
    float end_forth = luma_at(forth) - edge_luma;
    bool done_back = abs(end_back) >= gradient;
    bool done_forth = abs(end_forth) >= gradient;
    for (int i = 1; i < STEPS && !(done_back && done_forth); i++) {
        if (!done_back) {
            back -= along * STRIDE[i];
            end_back = luma_at(back) - edge_luma;
            done_back = abs(end_back) >= gradient;
        }
        if (!done_forth) {
            forth += along * STRIDE[i];
            end_forth = luma_at(forth) - edge_luma;
            done_forth = abs(end_forth) >= gradient;
        }
    }

    float distance_back = is_horizontal ? uv.x - back.x : uv.y - back.y;
    float distance_forth = is_horizontal ? forth.x - uv.x : forth.y - uv.y;
    bool nearer_back = distance_back < distance_forth;
    float span = distance_back + distance_forth;
    float edge_offset = 0.5 - min(distance_back, distance_forth) / span;
    // The shift only applies when the nearer end confirms which side of
    // the edge this pixel is on.
    bool centre_darker = m < edge_luma;
    bool end_matches = ((nearer_back ? end_back : end_forth) < 0.0) != centre_darker;
    float shift = end_matches ? edge_offset : 0.0;

    // Sub-pixel softening from how far the pixel is from its
    // neighbourhood's average.
    float average = (2.0 * (n + s + w + e) + nw + ne + sw + se) / 12.0;
    float speck = clamp(abs(average - m) / range, 0.0, 1.0);
    speck = (3.0 - 2.0 * speck) * speck * speck;
    shift = max(shift, speck * speck * g.fxaa.x);

    vec2 final_uv = uv;
    if (is_horizontal) {
        final_uv.y += shift * across;
    } else {
        final_uv.x += shift * across;
    }
    return textureLod(u_source, final_uv, 0.0).rgb;
}

void main() {
    o_color = chain_output(resolve(v_uv), v_pass0.x > 0.5, gl_FragCoord.xy);
}
