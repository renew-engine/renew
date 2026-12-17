#version 450
// Ink lines where the scene's geometry breaks: a jump in depth (a
// silhouette) or a turn of the surface (a crease).
//
// Depth edges use the second difference of raw depth across the pixel.
// Raw depth is linear across the screen on any flat surface, however
// steeply it is seen, so the second difference is zero there and only
// real discontinuities register — a floor running to the horizon draws
// no false lines. Under an orthographic projection raw depth is linear in
// distance, so there the same test runs on distance in metres. Taps are
// filtered by hand (depth images are sampled
// unfiltered), which keeps that property at fractional offsets and gives
// a thick line a soft, anti-aliased edge. The taps sit at least one
// texel out, so the thinnest line is two texels wide and always at full
// strength.
#define GLOBALS_SET 3
#include "globals.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_depth);
SAMPLED(2, u_normals);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

float depth_at(vec2 uv) {
    ivec2 size = textureSize(u_depth, 0);
    vec2 position = uv * vec2(size) - 0.5;
    vec2 base = floor(position);
    vec2 f = position - base;
    // The corner and the weights come from the same rounding, so a tap
    // that lands exactly on a texel centre reads that texel whichever
    // way the rounding fell.
    ivec2 low = clamp(ivec2(base), ivec2(0), size - 1);
    ivec2 high = clamp(ivec2(base) + 1, ivec2(0), size - 1);
    float a = texelFetch(u_depth, low, 0).r;
    float b = texelFetch(u_depth, ivec2(high.x, low.y), 0).r;
    float c = texelFetch(u_depth, ivec2(low.x, high.y), 0).r;
    float d = texelFetch(u_depth, high, 0).r;
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

// Whether a tap at `uv` lies within the image: between the outermost
// texel centres, where filtering needs no texel the image does not have.
bool on_image(vec2 uv, ivec2 size) {
    vec2 position = uv * vec2(size) - 0.5;
    return all(greaterThanEqual(position, vec2(-1e-3))) && all(lessThanEqual(position, vec2(size - 1) + 1e-3));
}

bool texel_on_image(ivec2 at, ivec2 size) {
    return all(greaterThanEqual(at, ivec2(0))) && all(lessThan(at, size));
}

float depth_texel(ivec2 at, ivec2 size) {
    return texelFetch(u_depth, clamp(at, ivec2(0), size - 1), 0).r;
}

// The view-space point of a texel: position and depth from the same
// (clamped) texel, so a point is never a texel's depth put somewhere else.
vec3 position_texel(ivec2 at, ivec2 size) {
    ivec2 inside = clamp(at, ivec2(0), size - 1);
    return view_position((vec2(inside) + 0.5) / vec2(size), depth_texel(inside, size));
}

// How far depth bends on one side of `at`, out to two texels along
// `step`. A side that leaves the image cannot be judged: past the border
// the clamped depth repeats, which reads as perfectly straight and would
// win. Without its nearer texel the side is unusable (never chosen over
// a usable one); with only the nearer texel it is usable but loses to a
// side that can be judged. Raw depth lies in 0..1, so a real bend is at
// most 4.
float side_bend(ivec2 at, ivec2 step, ivec2 size, float c) {
    if (!texel_on_image(at + step, size)) {
        return 1e30;
    }
    if (!texel_on_image(at + 2 * step, size)) {
        return 1e4;
    }
    return abs(depth_texel(at + 2 * step, size) - 2.0 * depth_texel(at + step, size) + c);
}

// The surface direction at `uv`. Without a normal image it is rebuilt
// from depth: on each axis the one-sided difference is taken on the side
// whose depth runs straightest (the smaller second difference), so the
// estimate never straddles a crease or a silhouette, and a crease reads
// as one unbroken line instead of a dashed one. At the picture border
// only the side inside the image is used.
vec3 normal_at(vec2 uv) {
    vec3 origin;
    vec3 ray;
    view_ray(uv, origin, ray);
    if (g.frame.w > 0.5) {
        return normalize(textureLod(u_normals, uv, 0.0).rgb * 2.0 - 1.0);
    }
    ivec2 size = textureSize(u_depth, 0);
    ivec2 at = clamp(ivec2(uv * vec2(size)), ivec2(0), size - 1);
    float c = depth_texel(at, size);
    ivec2 x = ivec2(1, 0);
    ivec2 y = ivec2(0, 1);
    bool use_left = side_bend(at, -x, size, c) < side_bend(at, x, size, c);
    bool use_up = side_bend(at, -y, size, c) < side_bend(at, y, size, c);
    vec3 p = position_texel(at, size);
    vec3 dx = use_left ? p - position_texel(at - x, size) : position_texel(at + x, size) - p;
    vec3 dy = use_up ? p - position_texel(at - y, size) : position_texel(at + y, size) - p;
    vec3 n = cross(dy, dx);
    // An image one texel across has no neighbour on that axis: the
    // surface is taken to face the eye.
    if (!(dot(n, n) > 1e-30)) {
        return -ray;
    }
    n = normalize(n);
    // Whichever way the screen axes run in view space, a visible surface
    // faces the eye.
    return dot(n, ray) > 0.0 ? -n : n;
}

// Depth as a quantity that runs linearly across the screen over any flat
// surface, so its second difference finds only real breaks: raw depth
// under perspective (it goes as one over distance), view distance under
// an orthographic projection (raw depth is linear in distance there, so
// a raw difference would be measured against the clip range).
float measure(float raw, bool ortho) {
    if (!ortho) {
        return raw;
    }
    vec4 v = g.inv_projection * vec4(0.0, 0.0, raw, 1.0);
    return -v.z / max(v.w, 1e-9);
}

void main() {
    vec3 scene = sane_sample(u_scene, v_uv);
    vec2 texel = 1.0 / vec2(textureSize(u_depth, 0));
    vec2 reach = texel * g.outline.x;
    vec2 dx = vec2(reach.x, 0.0);
    vec2 dy = vec2(0.0, reach.y);
    // Diagonal taps on the same circle: a small feature is ringed, not
    // marked with a cross, and an edge draws the same at any angle.
    vec2 da = reach * 0.70710678;
    vec2 db = vec2(da.x, -da.y);

    float centre = depth_at(v_uv);
    float left = depth_at(v_uv - dx);
    float right = depth_at(v_uv + dx);
    float up = depth_at(v_uv - dy);
    float down = depth_at(v_uv + dy);
    float a0 = depth_at(v_uv - da);
    float a1 = depth_at(v_uv + da);
    float b0 = depth_at(v_uv - db);
    float b1 = depth_at(v_uv + db);
    float nearest = max(max(centre, max(max(left, right), max(up, down))), max(max(a0, a1), max(b0, b1)));
    if (nearest <= 0.0) {
        o_color = vec4(scene, 1.0);
        return;
    }

    // Relative jump in depth, the same quantity under either projection.
    // A line through the centre with a tap past the picture border is
    // left out: the clamped depth there is not the surface, and its
    // second difference would ink the border of any surface whose depth
    // runs into it.
    bool ortho = orthographic();
    float mc = measure(centre, ortho);
    ivec2 size = textureSize(u_depth, 0);
    float bend = 0.0;
    float lines = 0.0;
    if (on_image(v_uv - dx, size) && on_image(v_uv + dx, size)) {
        bend += abs(measure(left, ortho) + measure(right, ortho) - 2.0 * mc);
        lines += 1.0;
    }
    if (on_image(v_uv - dy, size) && on_image(v_uv + dy, size)) {
        bend += abs(measure(up, ortho) + measure(down, ortho) - 2.0 * mc);
        lines += 1.0;
    }
    if (on_image(v_uv - da, size) && on_image(v_uv + da, size)) {
        bend += abs(measure(a0, ortho) + measure(a1, ortho) - 2.0 * mc);
        lines += 1.0;
    }
    if (on_image(v_uv - db, size) && on_image(v_uv + db, size)) {
        bend += abs(measure(b0, ortho) + measure(b1, ortho) - 2.0 * mc);
        lines += 1.0;
    }
    // An edge crosses three of the four lines through the centre, and
    // every line that is left when fewer remain.
    bend /= clamp(lines, 1.0, 3.0);
    float scale = ortho ? max(measure(nearest, true), 1e-4) : nearest;
    float depth_edge = bend / scale;

    // Surface turn, between neighbours that both hold geometry.
    vec3 n = normal_at(v_uv);
    float turn = 0.0;
    if (centre > 0.0) {
        if (left > 0.0) turn = max(turn, 1.0 - dot(n, normal_at(v_uv - dx)));
        if (right > 0.0) turn = max(turn, 1.0 - dot(n, normal_at(v_uv + dx)));
        if (up > 0.0) turn = max(turn, 1.0 - dot(n, normal_at(v_uv - dy)));
        if (down > 0.0) turn = max(turn, 1.0 - dot(n, normal_at(v_uv + dy)));
    }

    float soft = g.outline_fade.z;
    float depth_line = smoothstep(g.outline.y * (1.0 - 0.5 * soft), g.outline.y * (1.0 + soft), depth_edge);
    float normal_line = smoothstep(g.outline.z * (1.0 - 0.5 * soft), g.outline.z * (1.0 + soft), turn);
    float line = max(depth_line, normal_line);

    // Lines belong to the nearest surface under the kernel and fade with
    // its distance. Fog, when on, is laid over the inked picture by the
    // pass that follows.
    vec3 surface = view_position(v_uv, nearest);
    line *= 1.0 - smoothstep(g.outline_fade.x, g.outline_fade.y, -surface.z);
    line *= g.outline.w;
    o_color = vec4(mix(scene, g.outline_color.rgb, line), 1.0);
}
