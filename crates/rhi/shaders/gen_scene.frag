#version 450

layout(location = 0) in vec2 uv;
layout(location = 1) in vec4 tint;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform Globals {
    vec4 scale_offset;
    vec4 tint;
} globals;

layout(set = 0, binding = 2) uniform sampler2D albedo;

layout(push_constant) uniform Push {
    vec4 color;
    vec4 shift;
} push;

void main() {
    color = texture(albedo, uv) * tint * globals.tint * push.color;
}
