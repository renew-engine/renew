#version 450
// Depth-tested billboards in the scene target: one instance per
// billboard, facing the view the pass record describes.
#include "common.glsl"

layout(location = 0) in vec4 in_center;   // xyz world, w = rotation about the view axis
layout(location = 1) in vec4 in_size;     // xy = width and height in metres, z = 1 when locked to an axis
layout(location = 2) in vec4 in_color;
layout(location = 3) in vec4 in_uv_rect;  // u0, v0, u1, v1
layout(location = 4) in vec4 in_axis;     // xyz = world axis the quad's vertical edge follows when locked

layout(location = 0) out vec4 v_color;
layout(location = 1) out vec2 v_uv;
layout(location = 2) out vec3 v_world;

void main() {
    PassData pass = passes[push.pass_index];
    // The screen's own right and up in the world, whatever the view matrices' handedness.
    vec4 mid = pass.inverse_view_projection * vec4(0.0, 0.0, 1.0, 1.0);
    vec4 beside = pass.inverse_view_projection * vec4(1.0, 0.0, 1.0, 1.0);
    vec4 above = pass.inverse_view_projection * vec4(0.0, -1.0, 1.0, 1.0);
    vec3 camera_right = safe_normalize(beside.xyz / beside.w - mid.xyz / mid.w, vec3(1.0, 0.0, 0.0));
    vec3 camera_up = safe_normalize(above.xyz / above.w - mid.xyz / mid.w, vec3(0.0, 1.0, 0.0));

    int corner = gl_VertexIndex % 6;
    vec2 unit = vec2((corner == 1 || corner == 2 || corner == 4) ? 1.0 : 0.0,
                     (corner == 2 || corner == 4 || corner == 5) ? 1.0 : 0.0);
    vec2 local = (unit - 0.5) * in_size.xy;
    vec3 right = camera_right;
    vec3 up = camera_up;
    if (in_size.z > 0.5) {
        vec3 side = cross(in_axis.xyz, cross(camera_right, camera_up));
        right = safe_normalize(side, camera_right);
        if (dot(right, camera_right) < 0.0) {
            right = -right;
        }
        up = in_axis.xyz;
    } else {
        float s = sin(in_center.w);
        float c = cos(in_center.w);
        local = vec2(c * local.x - s * local.y, s * local.x + c * local.y);
    }
    vec3 world = in_center.xyz + right * local.x + up * local.y;
    gl_Position = pass.view_projection * vec4(world, 1.0);
    v_color = in_color;
    v_uv = vec2(mix(in_uv_rect.x, in_uv_rect.z, unit.x), mix(in_uv_rect.w, in_uv_rect.y, unit.y));
    v_world = world;
}
