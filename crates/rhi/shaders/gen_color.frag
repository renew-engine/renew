#version 450

// The interpolated vertex colour, unchanged.
layout(location = 0) in vec4 vertex_color;
layout(location = 0) out vec4 color;

void main() {
    color = vertex_color;
}
