#version 450
#extension GL_GOOGLE_include_directive : require

// The fragment stage shared by particle quads and ribbons (compiled
// twice; RIBBON selects the ribbon's texture mapping): atlas texel
// times instance colour, optional sun and ambient shading over a
// rounded normal, optional soft fade against scene depth, and one of
// three blends expressed through a single premultiplied pipeline —
// alpha, additive (coverage written as zero) and premultiplied.

layout(set = 0, binding = 0) uniform sampler2D atlas;
layout(set = 1, binding = 0) uniform sampler2D scene_depth;

#define VIEW_SET 2
#include "fx_view.glsl"

layout(location = 0) in vec4 v_colour;
layout(location = 1) in vec4 v_uv;
layout(location = 2) in vec4 v_params;
layout(location = 3) in vec3 v_right;
layout(location = 4) in vec3 v_up;
layout(location = 5) in vec3 v_face;
layout(location = 6) in vec4 v_local;
#ifdef RIBBON
layout(location = 7) in vec4 v_tile;
#endif

layout(location = 0) out vec4 out_colour;

float view_distance(float depth) {
    return (depth * view.depth_params.x + view.depth_params.y)
        / (depth * view.depth_params.z + view.depth_params.w);
}

void main() {
#ifdef RIBBON
    float along = v_uv.z > 0.5 ? fract(v_uv.y) : clamp(v_uv.y, 0.0, 1.0);
    vec4 texel = texture(atlas, mix(v_tile.xy, v_tile.zw, vec2(v_uv.x, along)));
#else
    vec4 texel = texture(atlas, v_uv.xy);
    if (v_params.w > 0.0) {
        texel = mix(texel, texture(atlas, v_uv.zw), v_params.w);
    }
#endif
    vec4 colour = texel * v_colour;

    // Soft particles: test against the scene by hand (the depth image is
    // being sampled, so it cannot also be the attachment) and fade out
    // over the last stretch before the surface behind.
    float fade = 1.0;
    if (view.viewport.z > 0.5) {
        float scene = texture(scene_depth, gl_FragCoord.xy * view.viewport.xy).r;
        // Reversed depth: larger is nearer.
        if (gl_FragCoord.z < scene) {
            discard;
        }
        if (v_params.z > 0.0 && scene > 0.0) {
            float gap = view_distance(scene) - view_distance(gl_FragCoord.z);
            fade = clamp(gap / v_params.z, 0.0, 1.0);
        }
    }

    if (v_params.y > 0.0) {
        // A normal that bulges toward the viewer across the quad, so a
        // flat sprite shades like a puff.
        vec2 p = v_local.xy;
        float bulge = sqrt(max(0.0, 1.0 - dot(p, p)));
        vec3 normal = normalize(v_right * p.x + v_up * p.y + v_face * (bulge + 0.35));
        float wrapped = clamp(dot(normal, -view.sun_direction.xyz) * 0.5 + 0.5, 0.0, 1.0);
        vec3 light = view.ambient.rgb + view.sun_color.rgb * wrapped;
        colour.rgb *= mix(vec3(1.0), light, v_params.y);
    }

    if (v_local.z > 0.0) {
        // A bright core down the middle of a ribbon.
        float core = 1.0 - smoothstep(0.0, v_local.z, abs(v_local.x));
        colour.rgb *= 1.0 + core * v_local.w;
    }

    colour.a *= fade;
    if (v_params.x < 0.5) {
        out_colour = vec4(colour.rgb * colour.a, colour.a);
    } else if (v_params.x < 1.5) {
        out_colour = vec4(colour.rgb * colour.a, 0.0);
    } else {
        // Premultiplied: the texel carries its own coverage; the
        // instance alpha scales the whole contribution, so an alpha
        // fade fades what is added as well as what is covered.
        out_colour = vec4(colour.rgb * (fade * v_colour.a), colour.a);
    }
}
