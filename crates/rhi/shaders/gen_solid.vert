#version 450

// A rectangle from the vertex index (six vertices, two triangles, both
// counter-clockwise in clip space), placed by push constants.
layout(push_constant) uniform Push {
    vec4 rect;   // xy: top-left corner in clip space, zw: size
    vec4 color;
    vec4 params; // x: depth
} push;

layout(location = 0) out vec2 uv;

const vec2 CORNERS[6] = vec2[6](
    vec2(0.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 0.0),
    vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0));

void main() {
    vec2 corner = CORNERS[gl_VertexIndex];
    uv = corner;
    gl_Position = vec4(push.rect.xy + corner * push.rect.zw, push.params.x, 1.0);
}
