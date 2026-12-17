#version 450

// The colour held by a uniform block: the block a draw selects with a
// per-draw offset.
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform Block {
    vec4 color;
} block;

void main() {
    color = block.color;
}
