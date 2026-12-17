#version 450
// The gallery's synthetic scene: world-space positions, normals and a
// colour whose alpha is an emissive strength.
layout(push_constant) uniform Push {
    mat4 view_projection;
    mat4 view;
} push;

layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
layout(location = 2) in vec4 a_color;

layout(location = 0) out vec3 v_normal;
layout(location = 1) out vec4 v_color;

void main() {
    v_normal = a_normal;
    v_color = a_color;
    gl_Position = push.view_projection * vec4(a_position, 1.0);
}
