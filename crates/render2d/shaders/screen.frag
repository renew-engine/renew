#version 450

// The upscaler: a low-resolution image onto its place in the target.
//
// params0.x selects the filter: 0 samples as the sampler says (nearest
// for integer pixel-perfect scaling), 1 is sharp bilinear: every source
// texel keeps a solid core and only the one-pixel band where two texels
// meet is blended, so pixel art at a non-integer scale keeps hard edges
// without uneven texel widths. params0.yz is the scale in target pixels
// per source texel along x and y.

layout(set = 0, binding = 0) uniform sampler2D source;

layout(push_constant) uniform Screen {
    vec4 dest;
    vec4 source_rect;
    vec4 params0;
    vec4 params1;
} screen;

layout(location = 0) in vec2 vertex_uv;
layout(location = 1) in vec2 vertex_local;

layout(location = 0) out vec4 fragment_color;

void main() {
    vec2 uv = vertex_uv;
    if (screen.params0.x > 0.5) {
        vec2 size = vec2(textureSize(source, 0));
        vec2 scale = max(screen.params0.yz, vec2(1.0));
        vec2 texel = uv * size;
        vec2 base = floor(texel);
        vec2 offset = fract(texel) - 0.5;
        vec2 core = 0.5 - 0.5 / scale;
        vec2 f = (offset - clamp(offset, -core, core)) * scale + 0.5;
        uv = (base + f) / size;
    }
    fragment_color = textureLod(source, uv, 0.0);
}
