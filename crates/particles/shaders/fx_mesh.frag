#version 450
#extension GL_GOOGLE_include_directive : require

// Mesh particles' fragment stage: vertex colour times the instance
// tint, shaded by the sun and ambient light, blended the same three
// ways the quads are.

#define VIEW_SET 0
#include "fx_view.glsl"

layout(location = 0) in vec4 v_colour;
layout(location = 1) in vec3 v_normal;
layout(location = 2) in vec2 v_params;

layout(location = 0) out vec4 out_colour;

void main() {
    vec4 colour = v_colour;
    if (v_params.y > 0.0) {
        vec3 normal = normalize(v_normal);
        float lambert = clamp(dot(normal, -view.sun_direction.xyz) * 0.5 + 0.5, 0.0, 1.0);
        vec3 light = view.ambient.rgb + view.sun_color.rgb * lambert * lambert;
        colour.rgb *= mix(vec3(1.0), light, v_params.y);
    }
    if (v_params.x < 0.5) {
        out_colour = vec4(colour.rgb * colour.a, colour.a);
    } else if (v_params.x < 1.5) {
        out_colour = vec4(colour.rgb * colour.a, 0.0);
    } else {
        // Premultiplied: with no texture to carry coverage, the instance
        // alpha scales the whole contribution, as for the quads.
        out_colour = vec4(colour.rgb * colour.a, colour.a);
    }
}
