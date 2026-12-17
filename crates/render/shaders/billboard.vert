#version 450
// Camera-facing quads: one instance per billboard.
layout(push_constant) uniform Push {
    mat4 view_projection;
    vec4 viewport;
    vec4 camera_right;
    vec4 camera_up;
    vec4 params;         // x = colour multiplier, y = 1 to sRGB-encode here
} push;

layout(location = 0) in vec4 in_center;   // xyz world, w = rotation about the view axis
layout(location = 1) in vec4 in_size;     // xy = width and height in metres, z = 1 when locked to an axis
layout(location = 2) in vec4 in_color;
layout(location = 3) in vec4 in_uv_rect;  // u0, v0, u1, v1
layout(location = 4) in vec4 in_axis;     // xyz = world axis the quad's vertical edge follows when locked

layout(location = 0) out vec4 v_color;
layout(location = 1) out vec2 v_uv;

void main() {
    int corner = gl_VertexIndex % 6;
    vec2 unit = vec2((corner == 1 || corner == 2 || corner == 4) ? 1.0 : 0.0,
                     (corner == 2 || corner == 4 || corner == 5) ? 1.0 : 0.0);
    vec2 local = (unit - 0.5) * in_size.xy;
    vec3 right = push.camera_right.xyz;
    vec3 up = push.camera_up.xyz;
    if (in_size.z > 0.5) {
        vec3 toward = cross(right, up);
        vec3 side = cross(in_axis.xyz, toward);
        float len = length(side);
        right = len > 1.0e-4 ? side / len : right;
        if (dot(right, push.camera_right.xyz) < 0.0) {
            right = -right;
        }
        up = in_axis.xyz;
    } else {
        float s = sin(in_center.w);
        float c = cos(in_center.w);
        local = vec2(c * local.x - s * local.y, s * local.x + c * local.y);
    }
    vec3 world = in_center.xyz + right * local.x + up * local.y;
    gl_Position = push.view_projection * vec4(world, 1.0);
    v_color = in_color;
    // The top of the quad shows the top of the image (v = v0).
    v_uv = vec2(mix(in_uv_rect.x, in_uv_rect.z, unit.x), mix(in_uv_rect.w, in_uv_rect.y, unit.y));
}
