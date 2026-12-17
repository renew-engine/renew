#version 450
// Depth of field, tidy-up: a 3x3 tent over the blurred image, which
// turns the remaining noise of the tap pattern into smooth bokeh.
#define GLOBALS_SET 1
#include "globals.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 t = 1.0 / vec2(textureSize(u_source, 0));
    vec4 sum = textureLod(u_source, v_uv, 0.0) * 4.0;
    sum += textureLod(u_source, v_uv + t * vec2(-1.0, 0.0), 0.0) * 2.0;
    sum += textureLod(u_source, v_uv + t * vec2(1.0, 0.0), 0.0) * 2.0;
    sum += textureLod(u_source, v_uv + t * vec2(0.0, -1.0), 0.0) * 2.0;
    sum += textureLod(u_source, v_uv + t * vec2(0.0, 1.0), 0.0) * 2.0;
    sum += textureLod(u_source, v_uv + t * vec2(-1.0, -1.0), 0.0);
    sum += textureLod(u_source, v_uv + t * vec2(1.0, -1.0), 0.0);
    sum += textureLod(u_source, v_uv + t * vec2(-1.0, 1.0), 0.0);
    sum += textureLod(u_source, v_uv + t * vec2(1.0, 1.0), 0.0);
    o_color = sum / 16.0;
}
