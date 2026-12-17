#version 450
// The outline hull's fragment stage: a fixed colour, or the surface's own
// base colour darkened, under scene fog.
#include "common.glsl"
#include "lighting.glsl"

layout(set = 1, binding = 0) uniform sampler2D base_color_map;

layout(location = 0) in vec3 v_world;
layout(location = 1) in vec3 v_normal;
layout(location = 2) in vec4 v_tangent;
layout(location = 3) in vec2 v_uv0;
layout(location = 4) in vec2 v_uv1;
layout(location = 5) in vec4 v_color;
layout(location = 6) flat in vec4 v_tint;
layout(location = 7) flat in uint v_material;

layout(location = 0) out vec4 out_color;

void main() {
    PassData pass = passes[push.pass_index];
    Globals g = globals[uint(pass.params.y + 0.5)];
    Material m = load_material(v_material);
    uint flags = m.kind.y;
    vec4 base = m.base_color * v_tint * texture(base_color_map, v_uv0);
    if ((flags & FLAG_VERTEX_COLORS) != 0u) {
        base.rgb *= v_color.rgb;
    }
    if (alpha_discards(m, base.a, gl_FragCoord.xy)) {
        discard;
    }
    vec3 color = m.outline.rgb;
    if ((flags & FLAG_OUTLINE_DARKEN) != 0u) {
        float grey = luminance(base.rgb);
        color = max(mix(vec3(grey), base.rgb, m.outline.y), vec3(0.0)) * m.outline.x;
        // A darkened line is still lit by the scene's ambient level, so
        // it does not glow at night.
        color *= clamp(luminance(ambient_light(g, vec3(0.0, 1.0, 0.0))) * 2.0 + luminance(g.sun_color.rgb) * 0.5, 0.0, 1.0);
    }
    if ((flags & FLAG_FOG) != 0u) {
        vec3 to_point = v_world - pass.camera_position.xyz;
        float distance = length(to_point);
        vec3 direction = pass.camera_forward.w > 0.5 ? to_point / max(distance, 1.0e-6) : pass.camera_forward.xyz;
        vec4 fog = fog_between(g, pass.camera_position.xyz, direction, distance);
        color = mix(color, fog.rgb, fog.a);
    }
    out_color = vec4(finite_color(color), 1.0);
}
