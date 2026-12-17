#version 450
// Depth-only fragment stage for surfaces with holes: discards below the
// material's alpha cutoff. With -DNORMALS it also writes the world-space
// shading normal (rgb = n * 0.5 + 0.5) for the depth and normal prepass.
#include "common.glsl"

layout(set = 1, binding = 0) uniform sampler2D base_color_map;
#ifdef NORMALS
layout(set = 1, binding = 2) uniform sampler2D normal_map;
#endif

// Without -DNORMALS this pairs with the depth-only vertex variant, which
// writes only the four values below.
#ifdef NORMALS
layout(location = 0) in vec3 v_world;
layout(location = 1) in vec3 v_normal;
layout(location = 2) in vec4 v_tangent;
layout(location = 4) in vec2 v_uv1;
layout(location = 8) flat in float v_winding;
#endif
layout(location = 3) in vec2 v_uv0;
layout(location = 5) in vec4 v_color;
layout(location = 6) flat in vec4 v_tint;
layout(location = 7) flat in uint v_material;

#ifdef NORMALS
layout(location = 0) out vec4 out_normal;
#endif

void main() {
    Material m = load_material(v_material);
    uint flags = m.kind.y;
    if ((flags & (FLAG_ALPHA_MASK | FLAG_DITHER)) != 0u) {
        float alpha = m.base_color.a * v_tint.a * texture(base_color_map, v_uv0).a;
        if ((flags & FLAG_VERTEX_COLORS) != 0u) {
            alpha *= v_color.a;
        }
        if (alpha_discards(m, alpha, gl_FragCoord.xy)) {
            discard;
        }
    }
#ifdef NORMALS
    vec3 n = safe_normalize(v_normal, vec3(0.0, 1.0, 0.0));
    bool front = gl_FrontFacing == (v_winding > 0.0);
    if ((flags & FLAG_FLAT) != 0u) {
        // The face normal, turned to the side the vertex normals say is out;
        // a back face is turned again below.
        vec3 face = safe_normalize(cross(dFdy(v_world), dFdx(v_world)), n);
        n = dot(face, n) < 0.0 ? -face : face;
    } else if ((flags & FLAG_NORMAL_MAP) != 0u) {
        vec3 t = safe_normalize(v_tangent.xyz - n * dot(n, v_tangent.xyz), vec3(1.0, 0.0, 0.0));
        vec3 b = cross(n, t) * v_tangent.w;
        vec3 tn = texture(normal_map, v_uv0).xyz * 2.0 - 1.0;
        tn.xy *= m.pbr.z;
        n = safe_normalize(t * tn.x + b * tn.y + n * tn.z, n);
    }
    if ((flags & FLAG_DOUBLE_SIDED) != 0u && !front) {
        n = -n;
    }
    out_normal = vec4(n * 0.5 + 0.5, 1.0);
#endif
}
