#version 450
// Debug lines: one instance per segment, expanded into a screen-space
// quad of the segment's width plus an antialiasing fringe.
layout(push_constant) uniform Push {
    mat4 view_projection;
    vec4 viewport;       // xy = size in pixels, zw = 1 / size
    vec4 camera_right;
    vec4 camera_up;
    vec4 params;         // x = colour multiplier, y = 1 to sRGB-encode here
} push;

layout(location = 0) in vec4 in_a;      // xyz world, w = width in pixels
layout(location = 1) in vec4 in_b;      // xyz world
layout(location = 2) in vec4 in_color;

layout(location = 0) out vec4 v_color;
layout(location = 1) out vec2 v_across; // x = signed distance from the centre line in pixels, y = half width

void main() {
    vec4 a = push.view_projection * vec4(in_a.xyz, 1.0);
    vec4 b = push.view_projection * vec4(in_b.xyz, 1.0);
    // Clip the segment to the near side of the eye so the divide is safe.
    const float NEAR_W = 1.0e-4;
    if (a.w < NEAR_W && b.w < NEAR_W) {
        gl_Position = vec4(2.0, 2.0, 2.0, 1.0);
        v_color = vec4(0.0);
        v_across = vec2(0.0);
        return;
    }
    if (a.w < NEAR_W) {
        a = mix(a, b, (NEAR_W - a.w) / (b.w - a.w));
    } else if (b.w < NEAR_W) {
        b = mix(b, a, (NEAR_W - b.w) / (a.w - b.w));
    }
    vec2 pa = a.xy / a.w * push.viewport.xy * 0.5;
    vec2 pb = b.xy / b.w * push.viewport.xy * 0.5;
    vec2 along = pb - pa;
    float len = length(along);
    along = len > 1.0e-5 ? along / len : vec2(1.0, 0.0);
    vec2 normal = vec2(-along.y, along.x);
    float half_width = in_a.w * 0.5 + 1.0;
    int corner = gl_VertexIndex % 6;
    // Two triangles: a-, a+, b+ and a-, b+, b-.
    bool at_b = corner == 2 || corner == 4 || corner == 5;
    float side = (corner == 1 || corner == 2 || corner == 4) ? 1.0 : -1.0;
    vec4 end = at_b ? b : a;
    vec2 offset_px = normal * side * half_width + along * (at_b ? 1.0 : -1.0);
    end.xy += offset_px * push.viewport.zw * 2.0 * end.w;
    gl_Position = end;
    v_color = in_color;
    v_across = vec2(side * half_width, in_a.w * 0.5);
}
