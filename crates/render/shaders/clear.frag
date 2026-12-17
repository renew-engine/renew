#version 450
// Resets a viewport of the prepass normal target (and, through the
// pipeline's depth state, its depth) before a view draws into it.
layout(location = 0) in vec2 v_ndc;
layout(location = 0) out vec4 out_normal;

void main() {
    out_normal = vec4(0.5, 0.5, 1.0, 0.0);
}
