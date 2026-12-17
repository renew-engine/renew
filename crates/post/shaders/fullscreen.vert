#version 450
// One triangle covering the target. Texture coordinates start at the
// top-left, which is where clip space starts here (clip Y points down).
// The two push vectors are per-pass constants; the fragment stage cannot
// read a push range, so they travel on as flat varyings.
layout(push_constant) uniform Push {
    vec4 pass0;
    vec4 pass1;
} push;

layout(location = 0) out vec2 v_uv;
layout(location = 1) flat out vec4 v_pass0;
layout(location = 2) flat out vec4 v_pass1;

void main() {
    vec2 corner = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    v_uv = corner;
    v_pass0 = push.pass0;
    v_pass1 = push.pass1;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
