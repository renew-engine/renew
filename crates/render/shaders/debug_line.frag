#version 450
layout(push_constant) uniform Push {
    mat4 view_projection;
    vec4 viewport;
    vec4 camera_right;
    vec4 camera_up;
    vec4 params;
} push;

layout(location = 0) in vec4 v_color;
layout(location = 1) in vec2 v_across;
layout(location = 0) out vec4 out_color;

void main() {
    float coverage = clamp(v_across.y + 0.5 - abs(v_across.x), 0.0, 1.0);
    float alpha = v_color.a * coverage;
    if (alpha <= 0.0) {
        discard;
    }
    vec3 color = v_color.rgb * push.params.x;
    if (push.params.y > 0.5) {
        color = clamp(color, 0.0, 1.0);
        color = mix(color * 12.92, 1.055 * pow(color, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), color));
    }
    out_color = vec4(color * alpha, alpha);
}
