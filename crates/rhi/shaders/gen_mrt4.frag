#version 450

// Writes a different constant to each of four colour targets.
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 first;
layout(location = 1) out vec4 second;
layout(location = 2) out vec4 third;
layout(location = 3) out vec4 fourth;

void main() {
    first = vec4(1.0, 0.0, 0.0, 1.0);
    second = vec4(0.0, 1.0, 0.0, 1.0);
    third = vec4(0.25, 0.25, 0.25, 0.25);
    fourth = vec4(0.0, 0.0, 1.0, 0.5);
}
