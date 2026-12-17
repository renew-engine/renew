#version 450
#extension GL_GOOGLE_include_directive : require

// Particle quads: six generated vertices per instance, oriented per
// instance — facing the camera, stretched along a velocity, upright
// about the vertical, or facing a fixed direction — with a flipbook
// frame (and the next, for cross-fading) chosen from the instance.
//
// The instance record is ninety-six bytes, six vec4s; `pack.rs`
// documents it and writes it. Change one and the other together.

#define VIEW_SET 2
#include "fx_view.glsl"

layout(location = 0) in vec4 pos_rot;      // centre, rotation (radians)
layout(location = 1) in vec4 size_frame;   // width, height, frame, orientation
layout(location = 2) in vec4 colour;       // straight alpha
layout(location = 3) in vec4 axis_frames;  // axis, frame count
layout(location = 4) in vec4 tile;         // min u, min v, max u, max v
layout(location = 5) in vec4 misc;         // blend, lit, soft distance, grid

layout(location = 0) out vec4 v_colour;
layout(location = 1) out vec4 v_uv;        // frame A in xy, frame B in zw
layout(location = 2) out vec4 v_params;    // blend, lit, soft distance, frame blend
layout(location = 3) out vec3 v_right;
layout(location = 4) out vec3 v_up;
layout(location = 5) out vec3 v_face;
layout(location = 6) out vec4 v_local;     // quad position in -1..1, core width, core gain

vec2 frame_uv(float frame, vec2 grid, vec2 corner01) {
    float column = mod(frame, grid.x);
    float row = floor(frame / grid.x);
    return mix(tile.xy, tile.zw, (vec2(column, row) + corner01) / grid);
}

void main() {
    const vec2 corners[6] = vec2[](
        vec2(-0.5, -0.5), vec2(0.5, -0.5), vec2(0.5, 0.5),
        vec2(-0.5, -0.5), vec2(0.5, 0.5), vec2(-0.5, 0.5)
    );
    vec2 corner = corners[gl_VertexIndex];
    vec3 centre = pos_rot.xyz;
    float orientation = size_frame.w;
    vec3 to_camera = normalize(view.camera_position.xyz - centre);

    vec3 right = view.camera_right.xyz;
    vec3 up = view.camera_up.xyz;
    vec3 face = -view.camera_forward.xyz;
    vec2 q = corner * size_frame.xy;
    float angle = pos_rot.w;

    if (orientation > 2.5) {
        // Facing a fixed direction.
        face = normalize(axis_frames.xyz);
        vec3 helper = abs(face.y) < 0.99 ? vec3(0.0, 1.0, 0.0) : vec3(1.0, 0.0, 0.0);
        right = normalize(cross(helper, face));
        up = cross(face, right);
    } else if (orientation > 1.5) {
        // Upright, turning about the vertical.
        up = vec3(0.0, 1.0, 0.0);
        vec3 side = cross(up, to_camera);
        right = dot(side, side) > 1e-8 ? normalize(side) : view.camera_right.xyz;
        face = cross(right, up);
    } else if (orientation > 0.5) {
        // Stretched: the axis is the quad's full length along its motion.
        float len = max(length(axis_frames.xyz), 1e-6);
        up = axis_frames.xyz / len;
        vec3 side = cross(up, to_camera);
        right = dot(side, side) > 1e-8 ? normalize(side) : view.camera_right.xyz;
        face = to_camera;
        q = vec2(corner.x * size_frame.x, corner.y * len);
        angle = 0.0;
    }
    float s = sin(angle);
    float c = cos(angle);
    q = vec2(q.x * c - q.y * s, q.x * s + q.y * c);
    vec3 world = centre + right * q.x + up * q.y;
    gl_Position = view.view_projection * vec4(world, 1.0);

    // The atlas is row-major from its top-left, so v runs down the quad.
    vec2 corner01 = vec2(corner.x + 0.5, 0.5 - corner.y);
    float grid = misc.w;
    float loops = floor(grid / 8192.0);
    grid -= loops * 8192.0;
    float cross_fade = floor(grid / 4096.0);
    grid -= cross_fade * 4096.0;
    float rows = floor(grid / 64.0);
    float columns = grid - rows * 64.0;
    float frames = max(axis_frames.w, 1.0);
    float frame = floor(size_frame.z);
    // A play-once sequence fades into its last frame and holds it.
    float next = loops > 0.5 ? mod(frame + 1.0, frames) : min(frame + 1.0, frames - 1.0);
    v_uv = vec4(frame_uv(frame, vec2(columns, rows), corner01),
                frame_uv(next, vec2(columns, rows), corner01));
    v_colour = colour;
    v_params = vec4(misc.x, misc.y, misc.z, cross_fade * fract(size_frame.z));
    v_right = right;
    v_up = up;
    v_face = face;
    v_local = vec4(corner * 2.0, 0.0, 0.0);
}
