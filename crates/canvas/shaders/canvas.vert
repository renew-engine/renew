#version 450

// One instance is one primitive. Six generated vertices span either the
// primitive's padded bounding quad (every analytic kind) or one triangle
// (KIND_TRIANGLE: vertices 3..5 collapse onto vertex 2).
//
// The per-instance record is 184 bytes. The locations below, the layout
// slice in `src/gpu.rs` and the encoder in `src/instance.rs` describe the
// same bytes and change together.

layout(location = 0) in vec4 a_rect;    // local bounds min.xy, max.xy          | triangle: p0.xy, p1.xy
layout(location = 1) in vec4 a_xform0;  // local -> physical px, linear part: a, b, c, d
layout(location = 2) in vec4 a_xform1;  // tx, ty, extra pad (local units), stroke width (local units, 0 = fill)
layout(location = 3) in vec4 a_shape0;  // kind-specific                         | triangle: p2.xy, uv2.xy
layout(location = 4) in vec4 a_shape1;  // kind-specific                         | triangle: s0, s1, s2, half width (px)
layout(location = 5) in vec4 a_color;   // premultiplied linear colour           | triangle: colour 0
layout(location = 6) in vec4 a_color2;  // secondary colour                      | triangle: colour 1
layout(location = 7) in vec4 a_uv;      // uv at the bounds' min and max         | triangle: uv0, uv1
layout(location = 8) in vec4 a_extra;   // kind-specific                         | triangle: colour 2
layout(location = 9) in vec4 a_paint;   // gradient geometry in local space
layout(location = 10) in vec4 a_clip;   // clip rectangle in physical px: min.xy, max.xy
layout(location = 11) in uvec2 a_flags; // x: kind | paint | switches, y: ramp slot | mask slot | texture slot

struct Ramp {
    vec4 offsets[2];
    vec4 colors[8];
};

struct ClipMask {
    vec4 row0;
    vec4 row1;
    vec4 radii;
    vec4 misc;
};

layout(std140, set = 3, binding = 0) uniform Frame {
    vec4 viewport; // 2/width, 2/height, width, height (physical px)
    vec4 origin;   // xy: where the canvas's top-left sits in the target, physical px
    vec4 reserved[2];
    Ramp ramps[64];
    ClipMask masks[95];
} frame;

layout(location = 0) out vec2 v_local;
layout(location = 1) out vec2 v_uv;
layout(location = 2) out vec4 v_color;
layout(location = 3) out float v_cov;
layout(location = 4) flat out vec4 f_shape0;
layout(location = 5) flat out vec4 f_shape1;
layout(location = 6) flat out vec4 f_color2;
layout(location = 7) flat out vec4 f_extra;
layout(location = 8) flat out vec4 f_paint;
layout(location = 9) flat out vec4 f_clip;
layout(location = 10) flat out vec4 f_uvrect;
layout(location = 11) flat out vec4 f_misc;  // bounds centre (local), stroke width, unused
layout(location = 12) flat out vec2 f_aa;    // local units per physical pixel: smallest, largest
layout(location = 13) flat out uvec2 f_flags;

const uint KIND_GLYPH = 5u;
const uint KIND_SDF_GLYPH = 6u;
const uint KIND_TRIANGLE = 7u;
const uint FLAG_NO_PAD = 1u << 19;
const uint FLAG_FLAT = 1u << 21;
const uint FLAG_PAD_LEFT = 1u << 22;
const uint FLAG_PAD_TOP = 1u << 23;
const uint FLAG_PAD_RIGHT = 1u << 24;
const uint FLAG_PAD_BOTTOM = 1u << 25;

void main() {
    uint kind = a_flags.x & 15u;

    // Singular values of the 2x2 linear part: how many physical pixels one
    // local unit covers along its most and least stretched directions.
    float sum = dot(a_xform0, a_xform0);
    float det = a_xform0.x * a_xform0.w - a_xform0.z * a_xform0.y;
    float disc = sqrt(max(sum * sum - 4.0 * det * det, 0.0));
    float s_max = sqrt(max(0.5 * (sum + disc), 1e-12));
    float s_min = sqrt(max(0.5 * (sum - disc), 1e-12));
    vec2 aa = vec2(1.0 / s_max, 1.0 / s_min);

    vec2 p;
    vec2 uv;
    vec4 color;
    float cov = 0.0;
    if (kind == KIND_TRIANGLE) {
        int i = min(gl_VertexIndex, 2);
        if (i == 0) {
            p = a_rect.xy;
            uv = a_uv.xy;
            color = a_color;
        } else if (i == 1) {
            p = a_rect.zw;
            uv = a_uv.zw;
            color = a_color2;
        } else {
            p = a_shape0.xy;
            uv = a_shape0.zw;
            color = a_extra;
        }
        // Tessellated geometry has one colour; its second colour group
        // carries a gradient's matrix instead.
        if ((a_flags.x & FLAG_FLAT) != 0u) {
            color = a_color;
        }
        cov = a_shape1[i];
    } else {
        // 0:(0,0) 1:(1,0) 2:(0,1) 3:(0,1) 4:(1,0) 5:(1,1)
        vec2 corner = vec2(
            float(gl_VertexIndex == 1 || gl_VertexIndex == 4 || gl_VertexIndex == 5),
            float(gl_VertexIndex == 2 || gl_VertexIndex == 3 || gl_VertexIndex == 5));
        // One physical pixel for the anti-aliasing ramp plus whatever the
        // primitive asked for (a blur's reach). Glyph quads are not padded:
        // their texels carry their own edge and a pad would reach the
        // neighbouring glyph in the atlas. The pieces of a sliced image
        // must meet their neighbours exactly, so they are padded only on
        // the sides that are the image's own outer edge.
        float pad = a_xform1.z + aa.y;
        vec4 sides = vec4(1.0);
        if (kind == KIND_GLYPH || kind == KIND_SDF_GLYPH) {
            sides = vec4(0.0);
        } else if ((a_flags.x & FLAG_NO_PAD) != 0u) {
            sides = vec4(
                float((a_flags.x & FLAG_PAD_LEFT) != 0u),
                float((a_flags.x & FLAG_PAD_TOP) != 0u),
                float((a_flags.x & FLAG_PAD_RIGHT) != 0u),
                float((a_flags.x & FLAG_PAD_BOTTOM) != 0u));
        }
        vec2 lo = a_rect.xy - pad * sides.xy;
        vec2 hi = a_rect.zw + pad * sides.zw;
        p = mix(lo, hi, corner);
        vec2 size = max(a_rect.zw - a_rect.xy, vec2(1e-6));
        uv = mix(a_uv.xy, a_uv.zw, (p - a_rect.xy) / size);
        color = a_color;
    }

    vec2 px = mat2(a_xform0.xy, a_xform0.zw) * p + a_xform1.xy;
    gl_Position = vec4(px * frame.viewport.xy - 1.0, 0.0, 1.0);

    v_local = p;
    v_uv = uv;
    v_color = color;
    v_cov = cov;
    f_shape0 = a_shape0;
    f_shape1 = a_shape1;
    f_color2 = a_color2;
    f_extra = a_extra;
    f_paint = a_paint;
    f_clip = a_clip;
    f_uvrect = a_uv;
    f_misc = vec4(0.5 * (a_rect.xy + a_rect.zw), a_xform1.w, 0.0);
    f_aa = aa;
    f_flags = a_flags;
}
