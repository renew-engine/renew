#version 450
// Scene light into the first target, view-space normals into the second.
// Lit surfaces take a sun and a sky term; emissive ones write their
// colour times their strength, far above display white.
layout(push_constant) uniform Push {
    mat4 view_projection;
    mat4 view;
} push;

layout(location = 0) in vec3 v_normal;
layout(location = 1) in vec4 v_color;

layout(location = 0) out vec4 o_color;
layout(location = 1) out vec4 o_normal;

void main() {
    vec3 n = normalize(v_normal);
    vec3 sun = normalize(vec3(0.45, 0.8, 0.4));
    vec3 lit = v_color.rgb
        * (max(dot(n, sun), 0.0) * vec3(2.2, 2.05, 1.8) + vec3(0.18, 0.24, 0.34) * (0.6 + 0.4 * n.y));
    vec3 color = v_color.a > 0.0 ? v_color.rgb * v_color.a : lit;
    o_color = vec4(color, 1.0);
    o_normal = vec4(normalize(mat3(push.view) * n) * 0.5 + 0.5, 1.0);
}
