#version 450
layout(push_constant) uniform Push {
    mat4 view_projection;
    vec4 viewport;
    vec4 camera_right;
    vec4 camera_up;
    vec4 params;
} push;

layout(set = 0, binding = 0) uniform sampler2D image;

layout(location = 0) in vec4 v_color;
layout(location = 1) in vec2 v_uv;
layout(location = 0) out vec4 out_color;

void main() {
    vec4 texel = texture(image, v_uv) * v_color;
    if (!(texel.a >= 1.0 / 255.0)) {
        discard;
    }
    vec3 color = texel.rgb * push.params.x;
    if (push.params.y > 0.5) {
        color = clamp(color, 0.0, 1.0);
        color = mix(color * 12.92, 1.055 * pow(color, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), color));
    }
    // z selects additive compositing: colour is added and coverage is not.
    out_color = vec4(color * texel.a, push.params.z > 0.5 ? 0.0 : texel.a);
}
