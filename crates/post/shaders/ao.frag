#version 450
// Ambient occlusion at half resolution. For each pixel a spiral of taps
// looks at the depth buffer around it; a tap whose surface point rises
// above the pixel's tangent plane, within the radius, blocks some of the
// sky. The estimator weights each tap by how far above the plane it is
// over its squared distance, with a falloff that reaches zero at the
// radius, so occlusion neither pops at the radius nor depends on how
// many taps land close by. The pixel's view distance is written beside
// its occlusion (linear, scaled by the intensity; the blur averages it
// and the composite applies the power and the distance fade) for the
// blur and the upsample that follow.
#define GLOBALS_SET 2
#include "globals.glsl"

SAMPLED(0, u_depth);
SAMPLED(1, u_normals);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

const float GOLDEN_ANGLE = 2.39996323;
// The estimator's scale: a crease at the default settings darkens as it
// did with the earlier twelve-tap estimator.
const float OCCLUSION_SCALE = 5.7;

vec3 position_at(vec2 uv) {
    return view_position(uv, textureLod(u_depth, uv, 0.0).r);
}

// `texel` is the depth texel `p` was read from; a bound normal image is
// read at the same texel, unfiltered, so a pixel on a silhouette is shaded
// with its own surface's normal and not one blended toward what lies
// behind it.
vec3 normal_at(vec2 uv, vec3 p, ivec2 texel) {
    if (g.frame.w > 0.5) {
        ivec2 normal_size = textureSize(u_normals, 0);
        ivec2 depth_size = textureSize(u_depth, 0);
        ivec2 at = normal_size == depth_size
            ? texel
            : clamp(ivec2(uv * vec2(normal_size)), ivec2(0), normal_size - 1);
        vec3 n = texelFetch(u_normals, at, 0).rgb * 2.0 - 1.0;
        if (g.frame.w > 1.5) {
            n = mat3(g.view) * n;
        }
        return normalize(n);
    }
    // No normal image: take the surface direction from depth, using on
    // each axis whichever neighbour is closer in depth so the estimate
    // does not straddle a silhouette. A neighbour past the picture border
    // is never used: the clamped depth there would put this texel's depth
    // one texel further out, a false step.
    vec2 t = 1.0 / vec2(textureSize(u_depth, 0));
    vec3 left = position_at(uv - vec2(t.x, 0.0));
    vec3 right = position_at(uv + vec2(t.x, 0.0));
    vec3 up = position_at(uv - vec2(0.0, t.y));
    vec3 down = position_at(uv + vec2(0.0, t.y));
    bool has_left = uv.x - t.x > 0.0;
    bool has_right = uv.x + t.x < 1.0;
    bool has_up = uv.y - t.y > 0.0;
    bool has_down = uv.y + t.y < 1.0;
    bool use_left = has_left && (!has_right || abs(left.z - p.z) < abs(right.z - p.z));
    bool use_up = has_up && (!has_down || abs(up.z - p.z) < abs(down.z - p.z));
    vec3 dx = use_left ? p - left : (has_right ? right - p : vec3(0.0));
    vec3 dy = use_up ? p - up : (has_down ? down - p : vec3(0.0));
    vec3 n = cross(dy, dx);
    // An image one texel across has no neighbour on that axis: the
    // surface is taken to face the eye.
    if (!(dot(n, n) > 1e-30)) {
        return -normalize(p);
    }
    n = normalize(n);
    // Whichever way the screen axes run in view space, a visible surface
    // faces the eye.
    return dot(n, p) > 0.0 ? -n : n;
}

void main() {
    // The full-resolution texel this half-resolution pixel stands for, and
    // its centre: depth, normal and position all come from it.
    ivec2 depth_size = textureSize(u_depth, 0);
    ivec2 texel = clamp(ivec2(v_uv * vec2(depth_size)), ivec2(0), depth_size - 1);
    vec2 uv = (vec2(texel) + 0.5) / vec2(depth_size);
    float depth = texelFetch(u_depth, texel, 0).r;
    if (is_sky(depth)) {
        o_color = vec4(0.0, SKY_DISTANCE, 0.0, 1.0);
        return;
    }
    vec3 p = view_position(uv, depth);
    vec3 n = normal_at(uv, p, texel);

    // How large the radius is on screen at this depth, measured rather
    // than derived so it holds for any projection.
    float metres_per_uv = length((view_position(uv + vec2(0.01, 0.0), depth) - p).xy) * 100.0;
    float radius = g.ao.x;
    float aspect = g.screen.x * g.screen.w;
    float reach = min(radius / max(metres_per_uv, 1e-6), 0.2);
    vec2 reach_uv = vec2(reach, reach * aspect);

    // The spiral is turned and nudged per pixel from a 4x4 tile. The
    // blur that follows is wider than the tile, so the pattern averages
    // out exactly instead of leaving low-frequency blotches behind.
    // Successive taps are a golden angle apart, which never repeats a
    // direction whatever the tap count.
    const float tile[16] = float[16](
        0.0, 8.0, 2.0, 10.0,
        12.0, 4.0, 14.0, 6.0,
        3.0, 11.0, 1.0, 9.0,
        15.0, 7.0, 13.0, 5.0);
    ivec2 cell = ivec2(gl_FragCoord.xy) & 3;
    float turn = (tile[cell.y * 4 + cell.x] + 0.5) / 16.0 * 2.0 * PI;
    float nudge = (tile[cell.x * 4 + (3 - cell.y)] + 0.5) / 16.0;
    int samples = int(g.ao_shape.x);
    float radius2 = radius * radius;
    // Taps cover the disc evenly by area (the radius goes as the square
    // root of the tap's share), so their mean is an estimate of the same
    // integral at any tap count: more taps only make it less noisy. Taps
    // spaced evenly in radius crowd the centre, where the estimator is
    // largest, and darkened the result as the count grew. The guard
    // against a tap at the pixel itself scales with the radius, so it
    // shapes every radius alike.
    float guard = 0.01 * radius2;
    float sum = 0.0;
    for (int i = 0; i < samples; i++) {
        float along = sqrt((float(i) + nudge) / float(samples));
        float angle = float(i) * GOLDEN_ANGLE + turn;
        vec2 offset = vec2(cos(angle), sin(angle)) * along * reach_uv;
        vec3 v = position_at(uv + offset) - p;
        float vv = dot(v, v);
        float vn = dot(v, n);
        float falloff = max(radius2 - vv, 0.0);
        sum += falloff * falloff * falloff * max((vn - g.ao.z) / (vv + guard), 0.0);
    }
    float occlusion = sum * OCCLUSION_SCALE / (radius2 * radius2 * radius2 * float(samples));
    // The estimate leaves linear: the blur averages it and the composite
    // shapes it (intensity, power, distance fade). Shaping first would
    // bend the noise before the blur averages it, and the result would
    // again depend on how noisy, so how many taps, the estimate was.
    // Anything past 16 is fully occluded at any intensity.
    o_color = vec4(min(occlusion * g.ao.y, 16.0), min(-p.z, SKY_DISTANCE * 0.9), 0.0, 1.0);
}
