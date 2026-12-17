#version 450

// Every primitive kind in one stage: signed distance for the analytic
// shapes, an integrated gaussian for shadows, texels for images, glyphs
// and path masks, interpolated strip distance for tessellated geometry.
// Coverage is resolved over one physical pixel whatever the transform.
// Output is premultiplied linear colour for a `src + dst * (1 - src.a)`
// pipeline; additive draws ride the same pipeline by writing zero alpha.

layout(set = 0, binding = 0) uniform sampler2D tex0;
layout(set = 1, binding = 0) uniform sampler2D tex1;
layout(set = 2, binding = 0) uniform sampler2D tex2;

struct Ramp {
    vec4 offsets[2];
    vec4 colors[8];
};

struct ClipMask {
    vec4 row0;  // xyz: physical px -> mask-local x, w: half width
    vec4 row1;  // xyz: physical px -> mask-local y, w: half height
    vec4 radii; // top-left, top-right, bottom-right, bottom-left
    vec4 misc;  // x: next mask slot + 1 (0 ends the chain), y: local units per physical px
};

layout(std140, set = 3, binding = 0) uniform Frame {
    vec4 viewport;
    vec4 origin;   // xy: where the canvas's top-left sits in the target, physical px
    vec4 reserved[2];
    Ramp ramps[64];
    ClipMask masks[95];
} frame;

// Triangle corners of strokes composited once: x, y (physical px), strip
// distance, end distance. A cell's triangles are consecutive.
layout(std430, set = 3, binding = 1) readonly buffer Cells {
    vec4 corners[];
} cells;

layout(location = 0) in vec2 v_local;
layout(location = 1) in vec2 v_uv;
layout(location = 2) in vec4 v_color;
layout(location = 3) in float v_cov;
layout(location = 4) flat in vec4 f_shape0;
layout(location = 5) flat in vec4 f_shape1;
layout(location = 6) flat in vec4 f_color2;
layout(location = 7) flat in vec4 f_extra;
layout(location = 8) flat in vec4 f_paint;
layout(location = 9) flat in vec4 f_clip;
layout(location = 10) flat in vec4 f_uvrect;
layout(location = 11) flat in vec4 f_misc;
layout(location = 12) flat in vec2 f_aa;
layout(location = 13) flat in uvec2 f_flags;

layout(location = 0) out vec4 o_color;

const uint KIND_ROUND_BOX = 0u;
const uint KIND_ELLIPSE = 1u;
const uint KIND_ARC = 2u;
const uint KIND_SHADOW = 3u;
const uint KIND_IMAGE = 4u;
const uint KIND_GLYPH = 5u;
const uint KIND_SDF_GLYPH = 6u;
const uint KIND_TRIANGLE = 7u;
const uint KIND_CELL = 8u;
const uint KIND_CONVEX = 9u;

const uint PAINT_LINEAR = 1u;
const uint PAINT_RADIAL = 2u;
const uint PAINT_SWEEP = 3u;

const uint SPREAD_REPEAT = 1u;
const uint SPREAD_REFLECT = 2u;

const uint FLAG_ROUND_CAPS = 1u << 8;
const uint FLAG_INNER = 1u << 9;
const uint FLAG_TILED = 1u << 10;
const uint FLAG_PREMULTIPLIED = 1u << 11;
const uint FLAG_RADIAL_FILL = 1u << 12;
const uint FLAG_TEXTURED = 1u << 13;
const uint FLAG_ADDITIVE = 1u << 14;
const uint FLAG_WOBBLE = 1u << 15;
const uint FLAG_FULL_CIRCLE = 1u << 16;
const uint FLAG_KNOCKOUT = 1u << 17;
const uint FLAG_ALPHA_ONLY = 1u << 18;
const uint FLAG_MSDF = 1u << 20;
const uint FLAG_RAMP_SRGB = 1u << 26;
const uint FLAG_DASHED = 1u << 27;

// How many nested clip masks one fragment walks.
const int MAX_CLIP_MASKS = 16;

const float TAU = 6.28318530718;

// Sampled with explicit gradients: the choice of mip level must not
// depend on which branch a neighbouring fragment took, and a tiled
// image's coordinate jumps at every seam.
vec4 slot_sample(uint slot, vec2 uv, vec2 dx, vec2 dy) {
    if (slot == 0u) {
        return textureGrad(tex0, uv, dx, dy);
    }
    if (slot == 1u) {
        return textureGrad(tex1, uv, dx, dy);
    }
    return textureGrad(tex2, uv, dx, dy);
}

vec2 slot_size(uint slot) {
    if (slot == 0u) {
        return vec2(textureSize(tex0, 0));
    }
    if (slot == 1u) {
        return vec2(textureSize(tex1, 0));
    }
    return vec2(textureSize(tex2, 0));
}

// Rounded box centred on the origin, half size `b`, radii in the order
// top-left, top-right, bottom-right, bottom-left (Y down).
float sd_round_box(vec2 p, vec2 b, vec4 r) {
    float rad = p.x < 0.0 ? (p.y < 0.0 ? r.x : r.w) : (p.y < 0.0 ? r.y : r.z);
    vec2 q = abs(p) - b + rad;
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2(0.0))) - rad;
}

// First-order distance to an ellipse: exact for a circle and on the
// boundary, accurate within the few pixels around it that matter.
float sd_ellipse(vec2 p, vec2 r) {
    r = max(r, vec2(1e-6));
    float k0 = length(p / r);
    float k1 = length(p / (r * r));
    if (k1 < 1e-9) {
        return -min(r.x, r.y);
    }
    return k0 * (k0 - 1.0) / k1;
}

// A ring between radii r0 and r1, cut to the sector symmetric about +X
// with half aperture `sc` = (sin, cos). Ends are flat, or round caps.
// With no inner radius the ring is a disc: its distance is to the rim
// alone, so the centre is solid.
float sd_ring_sector(vec2 p, float r0, float r1, vec2 sc, bool round_caps, bool full) {
    float mid = 0.5 * (r0 + r1);
    float hw = 0.5 * (r1 - r0);
    float d_ring = r0 > 0.0 ? abs(length(p) - mid) - hw : length(p) - r1;
    if (full) {
        return d_ring;
    }
    p.y = abs(p.y);
    vec2 c = vec2(sc.y, sc.x);
    bool inside = c.x * p.y - c.y * p.x <= 0.0;
    if (round_caps) {
        return inside ? d_ring : length(p - c * mid) - hw;
    }
    if (inside) {
        return max(d_ring, -length(p - c * max(dot(p, c), 0.0)));
    }
    return length(p - c * clamp(dot(p, c), r0, r1));
}

float erf_approx(float x) {
    float a = abs(x);
    float d = 1.0 + a * (0.278393 + a * (0.230389 + a * (0.000972 + a * 0.078108)));
    d *= d;
    d *= d;
    return sign(x) * (1.0 - 1.0 / d);
}

// The x extent of a rounded box at height y, |y| <= hs.y.
vec2 box_span(float y, vec2 hs, vec4 r) {
    float rl = y < 0.0 ? r.x : r.w;
    float rr = y < 0.0 ? r.y : r.z;
    float edge = hs.y - abs(y);
    float dl = max(rl - edge, 0.0);
    float dr = max(rr - edge, 0.0);
    float xl = -hs.x + rl - sqrt(max(rl * rl - dl * dl, 0.0));
    float xr = hs.x - rr + sqrt(max(rr * rr - dr * dr, 0.0));
    return vec2(xl, xr);
}

// A rounded box convolved with a gaussian of deviation `sigma`: the x
// integral is closed form per row, the y integral is eight slices over
// four deviations either way, whose weights are the exact gaussian mass
// of each slice.
float blurred_box(vec2 p, vec2 hs, vec4 r, float sigma) {
    float inv = 0.70710678 / sigma;
    float lo = max(p.y - 4.0 * sigma, -hs.y);
    float hi = min(p.y + 4.0 * sigma, hs.y);
    if (hi <= lo) {
        return 0.0;
    }
    float step_y = (hi - lo) / 8.0;
    float e0 = erf_approx((lo - p.y) * inv);
    float sum = 0.0;
    for (int i = 0; i < 8; ++i) {
        float y1 = lo + step_y * float(i + 1);
        float e1 = erf_approx((y1 - p.y) * inv);
        vec2 span = box_span(y1 - 0.5 * step_y, hs, r);
        float gx = erf_approx((span.y - p.x) * inv) - erf_approx((span.x - p.x) * inv);
        sum += gx * (e1 - e0);
        e0 = e1;
    }
    return clamp(0.25 * sum, 0.0, 1.0);
}

float hash21(vec2 p) {
    vec3 q = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

float value_noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    float a = mix(hash21(i), hash21(i + vec2(1.0, 0.0)), u.x);
    float b = mix(hash21(i + vec2(0.0, 1.0)), hash21(i + vec2(1.0, 1.0)), u.x);
    return mix(a, b, u.y);
}

// Displacement for hand-drawn edges: two octaves of value noise per axis.
// `w` = amplitude (local units), 1 / wavelength, seed, unused.
vec2 wobble(vec2 p, vec4 w) {
    vec2 q = p * w.y + vec2(w.z * 3.17, w.z * 1.73);
    float nx = value_noise(q) * 0.66 + value_noise(q * 2.0 + 7.0) * 0.34;
    float ny = value_noise(q + 19.0) * 0.66 + value_noise(q * 2.0 + 31.0) * 0.34;
    return (vec2(nx, ny) - 0.5) * 2.0 * w.x;
}

// Local units per physical pixel along the distance field's gradient,
// held between the transform's own extremes so that a discontinuity in
// the field can never produce a zero or a runaway.
float aa_scale(float d) {
    return clamp(length(vec2(dFdx(d), dFdy(d))), f_aa.x, f_aa.y);
}

float coverage(float d, float g) {
    return clamp(0.5 - d / g, 0.0, 1.0);
}

// Coverage of a band whose far edge is `2 * rho` behind its near edge:
// the two edge ramps overlap-add, which is exact for a band thinner than
// a pixel and changes nothing for a thick one.
float band_coverage(float d, float g, float rho) {
    float far = clamp(0.5 + (d + 2.0 * rho) / g, 0.0, 1.0);
    return max(coverage(d, g) + far - 1.0, 0.0);
}

// Coverage of an axis-aligned box of half size `hs` by a pixel-wide box
// filter along each axis: exact for a box of any width, however thin.
float box_coverage(vec2 q, vec2 hs, float g) {
    vec2 near = clamp((hs - abs(q)) / g + 0.5, 0.0, 1.0);
    vec2 far = clamp((hs + abs(q)) / g + 0.5, 0.0, 1.0);
    vec2 c = max(near + far - 1.0, vec2(0.0));
    return c.x * c.y;
}

vec3 srgb_decode(vec3 e) {
    e = max(e, vec3(0.0));
    return mix(e / 12.92, pow((e + 0.055) / 1.055, vec3(2.4)), step(vec3(0.04045), e));
}

vec4 paint(uint flags, uint kind) {
    uint mode = (flags >> 4) & 3u;
    if (mode == 0u) {
        return v_color;
    }
    float t;
    if (mode == PAINT_LINEAR) {
        t = dot(f_paint.xy, v_local) + f_paint.z;
    } else {
        // Into the gradient's own space, so that circles stay circles
        // and angles stay angles under any transform, mirrored or skewed.
        vec4 m = kind == KIND_SDF_GLYPH ? f_shape0 : f_color2;
        vec2 q = mat2(m.xy, m.zw) * (v_local - f_paint.xy);
        if (mode == PAINT_RADIAL) {
            t = length(q) * f_paint.z;
        } else {
            t = fract((atan(q.y, q.x) - f_paint.z) / TAU);
        }
    }
    uint spread = (flags >> 6) & 3u;
    if (spread == SPREAD_REPEAT) {
        t = fract(t);
    } else if (spread == SPREAD_REFLECT) {
        t = 1.0 - abs(fract(t * 0.5) * 2.0 - 1.0);
    } else {
        t = clamp(t, 0.0, 1.0);
    }
    uint slot = f_flags.y & 255u;
    vec4 c = frame.ramps[slot].colors[0];
    float prev = frame.ramps[slot].offsets[0].x;
    for (int i = 1; i < 8; ++i) {
        float next = frame.ramps[slot].offsets[i >> 2][i & 3];
        float k = clamp((t - prev) / max(next - prev, 1e-6), 0.0, 1.0);
        c = mix(c, frame.ramps[slot].colors[i], k);
        prev = next;
    }
    float alpha = max(c.a, 1e-5);
    if ((flags & FLAG_RAMP_SRGB) != 0u) {
        // The stops were stored display-encoded and blended that way.
        c.rgb = srgb_decode(c.rgb / alpha) * c.a;
    }
    // One display step of noise hides the bands of a slow ramp. The
    // amount of light one step is worth grows with the light.
    vec3 light = max(c.rgb / alpha, vec3(0.0));
    vec3 one_step = max(2.2 * pow(light, vec3(0.545)), vec3(0.0774)) / 255.0;
    float noise = hash21(gl_FragCoord.xy) - 0.5;
    c.rgb = max(c.rgb + noise * one_step * c.a, vec3(0.0));
    return c * v_color;
}

float clip_coverage() {
    // Clip geometry is in canvas pixels; the canvas may be a viewport that
    // does not start at the target's corner.
    vec2 fc = gl_FragCoord.xy - frame.origin.xy;
    vec2 lo = fc - f_clip.xy;
    vec2 hi = f_clip.zw - fc;
    float c = clamp(lo.x + 0.5, 0.0, 1.0) * clamp(lo.y + 0.5, 0.0, 1.0)
        * clamp(hi.x + 0.5, 0.0, 1.0) * clamp(hi.y + 0.5, 0.0, 1.0);
    uint slot = (f_flags.y >> 8) & 255u;
    for (int i = 0; i < MAX_CLIP_MASKS && slot != 0u; ++i) {
        ClipMask m = frame.masks[slot - 1u];
        vec2 q = vec2(dot(m.row0.xyz, vec3(fc, 1.0)), dot(m.row1.xyz, vec3(fc, 1.0)));
        float d = sd_round_box(q, vec2(m.row0.w, m.row1.w), m.radii);
        c *= clamp(0.5 - d / max(m.misc.y, 1e-6), 0.0, 1.0);
        slot = uint(m.misc.x);
    }
    return c;
}

// How much of the outline between a and b (a <= b, at most one period
// apart plus a pixel) lies on a dash; `offset` is the distance into the
// pattern at the outline's start.
float dash_on(float a, float b, float dash, float period, float offset) {
    float base = floor((a + offset) / period) * period - offset;
    float on = 0.0;
    for (int k = 0; k <= 2; ++k) {
        float start = base + float(k) * period;
        on += max(min(b, start + dash) - max(a, start), 0.0);
    }
    return on;
}

// The same along a closed outline of length `perimeter`, where a window
// running past either end continues from the other end.
float dash_on_closed(float a, float b, float dash, float period, float offset, float perimeter) {
    if (a < 0.0) {
        return dash_on(a + perimeter, perimeter, dash, period, offset)
            + dash_on(0.0, b, dash, period, offset);
    }
    if (b > perimeter) {
        return dash_on(a, perimeter, dash, period, offset)
            + dash_on(0.0, b - perimeter, dash, period, offset);
    }
    return dash_on(a, b, dash, period, offset);
}

// The area of the pixel square around the origin that lies inside the
// convex polygon `poly` (`n` = 3 or 4 corners, either winding, relative
// to the pixel's centre): the square clipped by each edge in turn.
float convex_area(vec2 poly[4], int n) {
    vec2 a = poly[1] - poly[0];
    vec2 b = poly[2] - poly[0];
    float turn = sign(a.x * b.y - a.y * b.x);
    vec2 piece[8];
    piece[0] = vec2(-0.5, -0.5);
    piece[1] = vec2(0.5, -0.5);
    piece[2] = vec2(0.5, 0.5);
    piece[3] = vec2(-0.5, 0.5);
    int count = 4;
    for (int e = 0; e < 4; ++e) {
        if (e >= n) {
            break;
        }
        vec2 p0 = poly[e];
        vec2 p1 = poly[(e + 1) % n];
        vec2 inward = turn * vec2(-(p1.y - p0.y), p1.x - p0.x);
        vec2 kept[8];
        int m = 0;
        for (int i = 0; i < 8; ++i) {
            if (i >= count) {
                break;
            }
            vec2 here = piece[i];
            vec2 next = piece[(i + 1) % count];
            float dh = dot(inward, here - p0);
            float dn = dot(inward, next - p0);
            if (dh >= 0.0 && m < 8) {
                kept[m++] = here;
            }
            if ((dh >= 0.0) != (dn >= 0.0) && m < 8) {
                kept[m++] = mix(here, next, dh / (dh - dn));
            }
        }
        count = m;
        for (int i = 0; i < 8; ++i) {
            piece[i] = kept[i];
        }
    }
    float area = 0.0;
    for (int i = 0; i < 8; ++i) {
        if (i >= count) {
            break;
        }
        vec2 p = piece[i];
        vec2 q = piece[(i + 1) % count];
        area += p.x * q.y - p.y * q.x;
    }
    return clamp(0.5 * abs(area), 0.0, 1.0);
}

void main() {
    uint flags = f_flags.x;
    uint kind = flags & 15u;
    uint slot = (f_flags.y >> 16) & 3u;
    vec2 uv_dx = dFdx(v_uv);
    vec2 uv_dy = dFdy(v_uv);
    vec2 uv_width = abs(uv_dx) + abs(uv_dy);
    vec2 p = v_local - f_misc.xy;
    vec4 color = paint(flags, kind);
    float cov = 1.0;

    if (kind == KIND_TRIANGLE) {
        // v_cov is the signed distance (px) from a strip's centre line and
        // f_shape1.w its half width: the two edge ramps overlap-add, which
        // stays exact for strips thinner than a pixel.
        float h = f_shape1.w;
        cov = clamp(h - v_cov + 0.5, 0.0, 1.0) + clamp(h + v_cov + 0.5, 0.0, 1.0) - 1.0;
        if ((flags & FLAG_TEXTURED) != 0u) {
            vec4 texel = slot_sample(slot, v_uv, uv_dx, uv_dy);
            if ((flags & FLAG_PREMULTIPLIED) == 0u) {
                texel.rgb *= texel.a;
            }
            color *= texel;
        } else {
            // v_uv.x is the distance (px) to the nearest open end.
            cov *= clamp(v_uv.x + 0.5, 0.0, 1.0);
        }
    } else if (kind == KIND_CELL) {
        // f_shape0: first corner, triangle count, strip half width. The
        // strongest coverage of any triangle over the pixel centre: a
        // stroke is composited once however its pieces overlap.
        uint first = uint(f_shape0.x);
        uint count = uint(f_shape0.y);
        float h = f_shape0.z;
        float best = 0.0;
        for (uint i = 0u; i < count; ++i) {
            uint at = first + 3u * i;
            vec4 a = cells.corners[at];
            vec4 b = cells.corners[at + 1u];
            vec4 c = cells.corners[at + 2u];
            vec2 ab = b.xy - a.xy;
            vec2 ac = c.xy - a.xy;
            vec2 aq = v_local - a.xy;
            float det = ab.x * ac.y - ab.y * ac.x;
            if (abs(det) < 1e-12) {
                continue;
            }
            float u = (aq.x * ac.y - aq.y * ac.x) / det;
            float v = (ab.x * aq.y - ab.y * aq.x) / det;
            float w = 1.0 - u - v;
            // Inclusive, so that a centre on an edge two triangles share
            // is never lost between them.
            if (min(min(u, v), w) < -1e-5) {
                continue;
            }
            float sd = w * a.z + u * b.z + v * c.z;
            float e = w * a.w + u * b.w + v * c.w;
            float k = clamp(h - sd + 0.5, 0.0, 1.0) + clamp(h + sd + 0.5, 0.0, 1.0) - 1.0;
            best = max(best, k * clamp(e + 0.5, 0.0, 1.0));
        }
        cov = best;
    } else if (kind == KIND_CONVEX) {
        // f_shape0, f_shape1: the corners in physical px (a fourth equal
        // to the third makes a triangle). Exact box-filtered coverage.
        vec2 poly[4];
        poly[0] = f_shape0.xy - v_local;
        poly[1] = f_shape0.zw - v_local;
        poly[2] = f_shape1.xy - v_local;
        poly[3] = f_shape1.zw - v_local;
        int n = all(equal(f_shape1.xy, f_shape1.zw)) ? 3 : 4;
        cov = convex_area(poly, n);
    } else if (kind == KIND_GLYPH) {
        // Glyph and mask coordinates are in atlas texels, so that an atlas
        // growing mid-frame leaves quads recorded earlier pointing at the
        // same texels.
        cov = slot_sample(slot, v_uv / slot_size(slot), vec2(0.0), vec2(0.0)).r;
    } else if (kind == KIND_SDF_GLYPH) {
        // f_extra: distance range in texels, outline px, softness px, dilate px.
        float px_per_texel = 1.0 / max(0.5 * (uv_width.x + uv_width.y), 1e-6);
        vec4 texel = slot_sample(slot, v_uv / slot_size(slot), vec2(0.0), vec2(0.0));
        // A multi-channel field keeps corners sharp: the distance is the
        // median of its three channels.
        float field = (flags & FLAG_MSDF) != 0u
            ? max(min(texel.r, texel.g), min(max(texel.r, texel.g), texel.b))
            : texel.r;
        float d = (field - 0.5) * f_extra.x * px_per_texel + f_extra.w;
        float fill = f_extra.z > 0.0
            ? smoothstep(-f_extra.z, f_extra.z, d)
            : clamp(d + 0.5, 0.0, 1.0);
        if (f_extra.y > 0.0) {
            float outer = clamp(d + f_extra.y + 0.5, 0.0, 1.0);
            color = mix(f_color2, color, fill);
            cov = outer;
        } else {
            cov = fill;
        }
    } else if (kind == KIND_IMAGE) {
        // f_shape0: half size of the coverage box, then its centre's offset
        // from the quad's own centre (non-zero for the pieces of a sliced
        // image, which share the whole image's box).
        vec2 hs = max(f_shape0.xy, vec2(1e-6));
        p -= f_shape0.zw;
        float d = sd_round_box(p, hs, f_shape1);
        float g = aa_scale(d);
        cov = coverage(d, g);
        vec2 uv = v_uv;
        vec2 dx = uv_dx;
        vec2 dy = uv_dy;
        if ((flags & FLAG_TILED) != 0u) {
            // f_extra: repeats across the quad, then the phase of the first.
            vec2 span = f_uvrect.zw - f_uvrect.xy;
            span = mix(vec2(1.0), span, greaterThan(abs(span), vec2(1e-9)));
            vec2 rel = (v_uv - f_uvrect.xy) / span * f_extra.xy + f_extra.zw;
            // An axis that does not repeat is held to the region, so that
            // an anti-aliasing margin on it never wraps to the far side.
            bvec2 once = bvec2(
                abs(f_extra.x - 1.0) < 1e-6 && f_extra.z == 0.0,
                abs(f_extra.y - 1.0) < 1e-6 && f_extra.w == 0.0);
            vec2 t = mix(fract(rel), clamp(rel, 0.0, 1.0), once);
            uv = mix(f_uvrect.xy, f_uvrect.zw, t);
            dx *= f_extra.xy;
            dy *= f_extra.xy;
        }
        // Held half a texel inside the region, so that filtering never
        // reaches a neighbour in an atlas.
        vec2 lo = min(f_uvrect.xy, f_uvrect.zw);
        vec2 hi = max(f_uvrect.xy, f_uvrect.zw);
        vec2 half_texel = 0.5 / slot_size(slot);
        uv = clamp(uv, min(lo + half_texel, hi), max(hi - half_texel, lo));
        vec4 texel = slot_sample(slot, uv, dx, dy);
        if ((flags & FLAG_PREMULTIPLIED) == 0u) {
            texel.rgb *= texel.a;
        }
        if ((flags & FLAG_ALPHA_ONLY) != 0u) {
            texel = vec4(texel.a);
        }
        color *= texel;
        if ((flags & FLAG_RADIAL_FILL) != 0u) {
            // f_extra: start angle, amount (negative = counter-clockwise).
            float amount = abs(f_extra.y);
            float a = (atan(p.y, p.x) - f_extra.x) / TAU;
            if (f_extra.y < 0.0) {
                a = -a;
            }
            // The turn of this angle nearest the middle of the sweep, so
            // that both of the sweep's edges have an inside and an outside.
            float u = fract(a - 0.5 * amount + 0.5) + 0.5 * amount - 0.5;
            float k = TAU * length(p) / g;
            cov *= clamp(0.5 + u * k, 0.0, 1.0) * clamp(0.5 + (amount - u) * k, 0.0, 1.0);
        }
    } else if (kind == KIND_SHADOW) {
        // f_extra: offset.xy, spread, sigma (all local units).
        vec2 hs = f_shape0.xy;
        float sigma = max(f_extra.w, 1e-4);
        if ((flags & FLAG_INNER) != 0u) {
            float d = sd_round_box(p, hs, f_shape1);
            vec2 inner = max(hs - f_extra.z, vec2(0.0));
            vec4 radii = clamp(f_shape1 - f_extra.z, vec4(0.0), vec4(min(inner.x, inner.y)));
            cov = coverage(d, aa_scale(d)) * (1.0 - blurred_box(p - f_extra.xy, inner, radii, sigma));
        } else {
            cov = blurred_box(p, hs, f_shape1, sigma);
            if ((flags & FLAG_KNOCKOUT) != 0u) {
                vec2 caster = max(hs - f_extra.z, vec2(0.0));
                vec4 radii = clamp(f_shape1 - f_extra.z, vec4(0.0), vec4(min(caster.x, caster.y)));
                float d = sd_round_box(p + f_extra.xy, caster, radii);
                cov *= 1.0 - coverage(d, aa_scale(d));
            }
        }
    } else {
        vec2 q = p;
        bool wobbly = (flags & FLAG_WOBBLE) != 0u;
        if (wobbly) {
            q += wobble(v_local, f_extra);
        }
        float w = f_misc.z;
        float d_outer;
        float d_inner = 1e9;
        // Half the thickness of the thinnest way through the shape, when
        // it is a band; large otherwise.
        float rho = 1e9;
        if (kind == KIND_ROUND_BOX) {
            d_outer = sd_round_box(q, f_shape0.xy, f_shape1);
            vec2 inner = f_shape0.xy - w;
            if (w > 0.0 && min(inner.x, inner.y) > 0.0) {
                d_inner = sd_round_box(q, inner, max(f_shape1 - w, vec4(0.0)));
            }
        } else if (kind == KIND_ELLIPSE) {
            d_outer = sd_ellipse(q, f_shape0.xy);
            vec2 inner = f_shape0.xy - w;
            if (w > 0.0 && min(inner.x, inner.y) > 0.0) {
                d_inner = sd_ellipse(q, inner);
            }
        } else {
            d_outer = sd_ring_sector(q, f_shape0.x, f_shape0.y, f_shape0.zw,
                (flags & FLAG_ROUND_CAPS) != 0u, (flags & FLAG_FULL_CIRCLE) != 0u);
            if (f_shape0.x > 0.0) {
                rho = 0.5 * (f_shape0.y - f_shape0.x);
            }
        }
        float g = aa_scale(d_outer);
        cov = band_coverage(d_outer, g, rho);
        if (kind == KIND_ARC && f_shape0.x <= 0.0 && (flags & FLAG_FULL_CIRCLE) == 0u
                && (flags & FLAG_ROUND_CAPS) == 0u && !wobbly) {
            // A sector's apex: the distance to its cut edges is zero there,
            // which reads as half covered whatever the sweep. Within a
            // pixel of the apex, blend towards the share of the pixel the
            // sector's angle takes.
            float t = clamp(length(q) / g, 0.0, 1.0);
            float share = 2.0 * atan(f_shape0.z, f_shape0.w) / TAU;
            cov = mix(share, cov, t);
        }
        if (d_inner < 1e8) {
            cov = max(cov - coverage(d_inner, g), 0.0);
        } else if (kind != KIND_ARC && min(f_shape0.x, f_shape0.y) < 0.5 * g) {
            // A filled box or ellipse thinner than a pixel: the distance
            // field's single ramp would draw it up to twice too heavy.
            // Filter its bounding box exactly and scale by how much of
            // that box the shape fills.
            float area = 0.7854;
            if (kind == KIND_ROUND_BOX) {
                float cut = 0.2146 * dot(f_shape1 * f_shape1, vec4(1.0));
                area = 1.0 - cut / max(4.0 * f_shape0.x * f_shape0.y, 1e-12);
            }
            cov = box_coverage(q, f_shape0.xy, g) * area;
        }
        if ((flags & FLAG_DASHED) != 0u && !wobbly) {
            // A dashed straight rule. f_extra: dash length, gap length,
            // distance into the pattern at the box's left end (all local
            // units along X).
            // The share of a pixel-wide window along the rule that falls
            // on a dash: exact for dashes and gaps of any length, since
            // the recorder sends only periods of two pixels or more.
            float period = max(f_extra.x + f_extra.y, 1e-6);
            // Distance along the dashed line: from the rule's left end,
            // or round a rectangle's centre line clockwise from its
            // top-left corner. A pixel belongs to the nearer side; the
            // square beyond a corner takes the corner's own distance, as
            // a mitred join does.
            float s = q.x + f_shape0.x;
            if (w > 0.0) {
                vec2 c = max(f_shape0.xy - 0.5 * w, vec2(0.0));
                vec2 a = abs(q);
                if (a.y - c.y > a.x - c.x) {
                    float x = clamp(q.x, -c.x, c.x);
                    s = q.y < 0.0 ? x + c.x : 3.0 * c.x + 2.0 * c.y - x;
                } else {
                    float y = clamp(q.y, -c.y, c.y);
                    s = q.x > 0.0 ? 2.0 * c.x + c.y + y : 4.0 * c.x + 3.0 * c.y - y;
                }
            }
            float on;
            if (w > 0.0) {
                // Round a rectangle: the outline is closed, so a window
                // past its start reads its end. The square beyond a corner
                // belongs to both sides: covered where a dash runs through
                // the corner, not where one starts or ends at it, as a
                // mitred join of tessellated dashes.
                vec2 c = max(f_shape0.xy - 0.5 * w, vec2(0.0));
                float perimeter = 4.0 * (c.x + c.y);
                vec2 a = abs(q);
                if (a.x > c.x && a.y > c.y) {
                    float before = dash_on_closed(s - g, s, f_extra.x, period, f_extra.z, perimeter);
                    float after = dash_on_closed(s, s + g, f_extra.x, period, f_extra.z, perimeter);
                    on = min(before, after);
                } else {
                    on = dash_on_closed(s - 0.5 * g, s + 0.5 * g, f_extra.x, period, f_extra.z, perimeter);
                }
            } else {
                on = dash_on(s - 0.5 * g, s + 0.5 * g, f_extra.x, period, f_extra.z);
            }
            cov *= clamp(on / max(g, 1e-6), 0.0, 1.0);
        }
    }

    vec4 result = color * (cov * clip_coverage());
    if ((flags & FLAG_ADDITIVE) != 0u) {
        result.a = 0.0;
    }
    o_color = result;
}
