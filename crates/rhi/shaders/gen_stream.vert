#version 450

// Immediate geometry: clip-space position and a packed colour per
// vertex.
layout(location = 0) in vec2 position;
layout(location = 1) in vec4 vertex_color;
layout(location = 0) out vec4 color;

void main() {
    color = vertex_color;
    gl_Position = vec4(position, 0.5, 1.0);
    gl_PointSize = 1.0;
}
