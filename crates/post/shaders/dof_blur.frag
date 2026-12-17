#version 450
// Depth of field, the blur itself: a disc of taps the size of the
// largest blur circle. Each tap lands in one of two layers. Background:
// a tap counts only if both it and this pixel are blurred enough to
// reach each other, so sharp subjects are not smeared outward and the
// background does not creep in over them. Foreground: a tap in front of
// the focus plane spreads over everything behind it, as a near object
// out of focus does. The layers are composited foreground over
// background, and alpha says how much foreground covers this pixel.
#define GLOBALS_SET 1
#include "globals.glsl"
#include "dof.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

const int TAPS = 40;
const float GOLDEN_ANGLE = 2.39996323;
const float MARGIN = 2.0;

void main() {
    vec2 texel = 1.0 / vec2(textureSize(u_source, 0));
    vec4 centre = textureLod(u_source, v_uv, 0.0);
    float centre_coc = coc_decode(centre.a);
    float largest = g.dof.z;
    float turn = gradient_noise(gl_FragCoord.xy) * 2.0 * PI;

    vec4 background = vec4(0.0);
    vec4 foreground = vec4(0.0);
    for (int i = 0; i < TAPS; i++) {
        float reach = sqrt((float(i) + 0.5) / float(TAPS)) * largest;
        float angle = float(i) * GOLDEN_ANGLE + turn;
        vec4 tap = textureLod(u_source, v_uv + vec2(cos(angle), sin(angle)) * reach * texel, 0.0);
        float coc = coc_decode(tap.a);
        float behind = max(min(centre_coc, coc), 0.0);
        float bw = clamp((behind - reach + MARGIN) / MARGIN, 0.0, 1.0);
        // Foreground counts from the same quarter-texel ramp as the
        // composite's background, so nothing switches on at one size.
        float fw = clamp((-coc - reach + MARGIN) / MARGIN, 0.0, 1.0) * smoothstep(0.25, 1.0, -coc);
        background += vec4(tap.rgb, 1.0) * bw;
        foreground += vec4(tap.rgb, 1.0) * fw;
    }
    vec3 back = background.a > 0.0 ? background.rgb / background.a : centre.rgb;
    vec3 front = foreground.a > 0.0 ? foreground.rgb / foreground.a : centre.rgb;
    // The share of the disc that foreground taps filled, opened up a
    // little so a thin near object still reads as covering.
    float cover = clamp(foreground.a * PI / float(TAPS), 0.0, 1.0);
    o_color = vec4(mix(back, front, cover), cover);
}
