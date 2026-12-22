#version 450

// A screen pass: one quad over a destination rectangle of the target,
// sampling a source image over a source rectangle. The upscaler and
// every custom screen effect share this stage and its push constants.
//
// Push constants (64 bytes), the interface a custom fragment stage
// declares too:
//   dest    destination rectangle in clip space: x0, y0, x1, y1
//   source  source rectangle in UV: u0, v0, u1, v1
//   params  eight floats the effect defines (two vec4)
// Outputs: location 0 = source UV, location 1 = 0..1 across the
// destination.

layout(push_constant) uniform Screen {
    vec4 dest;
    vec4 source;
    vec4 params0;
    vec4 params1;
} screen;

layout(location = 0) out vec2 vertex_uv;
layout(location = 1) out vec2 vertex_local;

void main() {
    const vec2 select[6] = vec2[](
        vec2(0.0, 0.0),
        vec2(1.0, 0.0),
        vec2(0.0, 1.0),
        vec2(1.0, 0.0),
        vec2(1.0, 1.0),
        vec2(0.0, 1.0)
    );
    vec2 corner = select[gl_VertexIndex];
    gl_Position = vec4(mix(screen.dest.xy, screen.dest.zw, corner), 0.0, 1.0);
    vertex_uv = mix(screen.source.xy, screen.source.zw, corner);
    vertex_local = corner;
}
