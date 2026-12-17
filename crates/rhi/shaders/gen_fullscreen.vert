#version 450

// One triangle covering the whole target, generated from the vertex
// index: no vertex input. `uv` is (0, 0) at the top-left corner and
// (1, 1) at the bottom-right.
layout(location = 0) out vec2 uv;

void main() {
    vec2 corner = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    uv = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
