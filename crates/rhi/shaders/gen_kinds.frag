#version 450

// One sample from each non-2D image kind; `params.x` selects which is
// shown: 0 cube (direction in `tint.xyz`), 1 array (layer in `params.y`),
// 2 volume (depth coordinate in `params.y`).
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform samplerCube cube_map;
layout(set = 0, binding = 1) uniform sampler2DArray layers;
layout(set = 0, binding = 2) uniform sampler3D volume;

layout(push_constant) uniform Push {
    vec4 tint;
    vec4 params;
} push;

void main() {
    if (push.params.x < 0.5) {
        color = texture(cube_map, push.tint.xyz);
    } else if (push.params.x < 1.5) {
        color = texture(layers, vec3(uv, push.params.y));
    } else {
        color = texture(volume, vec3(uv, push.params.y));
    }
}
