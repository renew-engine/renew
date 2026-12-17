#version 450
// Scene-referred colour to the target: exposure, a tone curve, and the
// transfer function when the target does not apply it itself.
layout(set = 0, binding = 0) uniform sampler2D scene;

layout(push_constant) uniform Push {
    vec4 params;   // x = exposure, y = curve (0 none, 1 Reinhard, 2 filmic), z = 1 to sRGB-encode here,
                   // w = 1 to keep the scene's coverage as straight alpha (render targets)
    vec4 rect;     // source uv = v_uv * rect.zw + rect.xy
} push;

layout(location = 0) in vec2 v_ndc;
layout(location = 0) out vec4 out_color;

vec3 filmic(vec3 x) {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}

void main() {
    vec2 uv = (v_ndc * 0.5 + 0.5) * push.rect.zw + push.rect.xy;
    vec4 texel = textureLod(scene, uv, 0.0);
    vec3 color = texel.rgb;
    float alpha = 1.0;
    if (push.params.w > 0.5) {
        // The scene target is premultiplied; the picture leaves as
        // straight alpha, so it can be composited over something else.
        alpha = clamp(texel.a, 0.0, 1.0);
        color = alpha > 1.0e-4 ? color / alpha : vec3(0.0);
    }
    if (any(isnan(color)) || any(isinf(color)) || isnan(alpha)) {
        color = vec3(0.0);
        alpha = push.params.w > 0.5 ? 0.0 : 1.0;
    }
    color = max(color, vec3(0.0)) * push.params.x;
    if (push.params.y > 1.5) {
        color = filmic(color);
    } else if (push.params.y > 0.5) {
        float l = dot(color, vec3(0.2126, 0.7152, 0.0722));
        color *= 1.0 / (1.0 + l);
    }
    color = clamp(color, 0.0, 1.0);
    if (push.params.z > 0.5) {
        color = mix(color * 12.92, 1.055 * pow(color, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), color));
    }
    out_color = vec4(color, alpha);
}
