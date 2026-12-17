#version 450
#extension GL_GOOGLE_include_directive : require

// Ribbon segments: six generated vertices per instance spanning two
// cross-sections of a tessellated strip. Consecutive segments share a
// cross-section, so the strip is continuous through corners.
//
// The instance record is one hundred and twenty-eight bytes, eight
// vec4s; `pack.rs` documents it and writes it.

#define VIEW_SET 2
#include "fx_view.glsl"

layout(location = 0) in vec4 a_centre;   // centre, v
layout(location = 1) in vec4 b_centre;
layout(location = 2) in vec4 a_side;     // half-width vector, blend
layout(location = 3) in vec4 b_side;     // half-width vector, soft distance
layout(location = 4) in vec4 a_colour;
layout(location = 5) in vec4 b_colour;
layout(location = 6) in vec4 tile;
layout(location = 7) in vec4 misc;       // core width, core gain, lit, tiled

layout(location = 0) out vec4 v_colour;
layout(location = 1) out vec4 v_uv;      // u across, v along, tiled flag, unused
layout(location = 2) out vec4 v_params;  // blend, lit, soft distance, unused
layout(location = 3) out vec3 v_right;
layout(location = 4) out vec3 v_up;
layout(location = 5) out vec3 v_face;
layout(location = 6) out vec4 v_local;   // across in -1..1, unused, core width, core gain
layout(location = 7) out vec4 v_tile;

void main() {
    const vec2 corners[6] = vec2[](
        vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(-1.0, 0.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)
    );
    vec2 corner = corners[gl_VertexIndex];
    bool far_end = corner.y > 0.5;
    vec4 centre = far_end ? b_centre : a_centre;
    vec3 side = far_end ? b_side.xyz : a_side.xyz;
    vec3 world = centre.xyz + side * corner.x;
    gl_Position = view.view_projection * vec4(world, 1.0);

    v_colour = far_end ? b_colour : a_colour;
    v_uv = vec4(corner.x * 0.5 + 0.5, centre.w, misc.w, 0.0);
    v_params = vec4(a_side.w, misc.z, b_side.w, 0.0);
    vec3 along = b_centre.xyz - a_centre.xyz;
    vec3 normal = cross(a_side.xyz + b_side.xyz, along);
    v_face = dot(normal, normal) > 1e-12 ? normalize(normal) : vec3(0.0, 1.0, 0.0);
    v_right = vec3(0.0);
    v_up = vec3(0.0);
    v_local = vec4(corner.x, 0.0, misc.x, misc.y);
    v_tile = tile;
}
