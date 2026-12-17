// The per-view block every effect stage reads: the camera, what turns
// a stored depth back into a distance, and the scene's light. Included
// by each stage with VIEW_SET naming its descriptor set.
layout(set = VIEW_SET, binding = 0) uniform View {
    mat4 view_projection;
    vec4 camera_right;
    vec4 camera_up;
    vec4 camera_forward;
    vec4 camera_position;
    // distance = (d * x + y) / (d * z + w) for a stored depth d.
    vec4 depth_params;
    // 1 / width, 1 / height, soft particles enabled, unused.
    vec4 viewport;
    // The direction sunlight travels.
    vec4 sun_direction;
    vec4 sun_color;
    vec4 ambient;
} view;
