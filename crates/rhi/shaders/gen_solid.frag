#version 450

// The push-constant colour, unchanged.
layout(push_constant) uniform Push {
    vec4 rect;
    vec4 color;
    vec4 params;
} push;

layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

void main() {
    color = push.color;
}
