#version 450
#extension GL_GOOGLE_include_directive : require

// Mesh particles: one instance of a caller-supplied mesh per particle,
// scaled, tumbled about a per-particle axis, and placed.
//
// Per vertex: the rendering crate's shared mesh record — position,
// colour, texture coordinate, normal, tangent. Per instance: eighty
// bytes, five vec4s; `pack.rs` documents the record and writes it.

#define VIEW_SET 0
#include "fx_view.glsl"

layout(location = 0) in vec3 position;
layout(location = 1) in vec4 vertex_colour;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec3 normal;
layout(location = 4) in vec4 tangent;

layout(location = 5) in vec4 centre_angle;  // centre, angle (radians)
layout(location = 6) in vec4 spin_axis;     // unit axis
layout(location = 7) in vec4 scale_lit;     // scale, lit
layout(location = 8) in vec4 tint;          // straight alpha
layout(location = 9) in vec4 misc;          // blend, unused, unused, unused

layout(location = 0) out vec4 v_colour;
layout(location = 1) out vec3 v_normal;
layout(location = 2) out vec2 v_params;     // blend, lit

vec3 turn(vec3 v, vec3 axis, float s, float c) {
    return v * c + cross(axis, v) * s + axis * dot(axis, v) * (1.0 - c);
}

void main() {
    float s = sin(centre_angle.w);
    float c = cos(centre_angle.w);
    vec3 axis = spin_axis.xyz;
    vec3 world = centre_angle.xyz + turn(position * scale_lit.xyz, axis, s, c);
    gl_Position = view.view_projection * vec4(world, 1.0);
    v_colour = vertex_colour * tint;
    v_normal = turn(normal / max(scale_lit.xyz, vec3(1e-6)), axis, s, c);
    v_params = vec2(misc.x, scale_lit.w);
}
