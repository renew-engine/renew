#version 450

// A hardware depth comparison: the fraction of the comparison that
// passes for the reference depth in `params.y`, as grey. `params.x`
// selects the raw depth instead (1.0).
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform sampler2DShadow shadow_map;
layout(set = 0, binding = 1) uniform sampler2D depth_map;

layout(push_constant) uniform Push {
    vec4 tint;
    vec4 params;
} push;

void main() {
    float lit = texture(shadow_map, vec3(uv, push.params.y));
    float depth = texture(depth_map, uv).r;
    color = vec4(mix(vec3(lit), vec3(depth), push.params.x), 1.0);
}
