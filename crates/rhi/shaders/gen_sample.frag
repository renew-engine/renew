#version 450

// Samples one image at an explicit level of detail and scales it.
// Push constants are read here, in the fragment stage.
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform sampler2D source;

layout(push_constant) uniform Push {
    vec4 tint;
    vec4 params; // x: level of detail
} push;

void main() {
    color = textureLod(source, uv, push.params.x) * push.tint;
}
