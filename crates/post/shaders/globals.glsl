// The one uniform block every pass of the chain reads, and the helpers
// built on it. A pass defines GLOBALS_SET (the set after its sampled
// slots) before including this file.
//
// The block is vec4s and mat4s only, so std140 lays it out exactly as
// the host writes it: sixteen bytes per vec4, in declaration order. The
// host side names every field in the same order and a unit test compares
// the two lists.

// A pass declares its images with SAMPLED(slot, name), slots counted
// from zero. Each slot is its own descriptor set and the block follows
// the last; with POST_SINGLE_SET defined, the block and every image
// share set 0 instead (the block at binding 0).
#ifdef POST_SINGLE_SET
#define SAMPLED(slot, name) layout(set = 0, binding = 1 + slot) uniform sampler2D name
#define GLOBALS_LAYOUT layout(std140, set = 0, binding = 0)
#else
#define SAMPLED(slot, name) layout(set = slot, binding = 0) uniform sampler2D name
#define GLOBALS_LAYOUT layout(std140, set = GLOBALS_SET, binding = 0)
#endif

GLOBALS_LAYOUT uniform Globals {
    mat4 inv_projection;    // clip -> view
    mat4 inv_view;          // view -> world
    mat4 view;              // world -> view
    mat4 reprojection;      // this frame's clip -> last frame's clip
    vec4 screen;            // output width, height, 1/width, 1/height
    vec4 frame;             // time (s), frame index, pixel scale (output height / 1080), normal mode (0 none, 1 view, 2 world)
    vec4 exposure;          // manual multiplier, min log2, max log2, compensation log2
    vec4 exposure_adapt;    // blend toward brighter, blend toward darker, metering (0 average, 1 centre), history valid
    vec4 bloom;             // threshold, knee, clamp, scatter
    vec4 bloom_tint;        // tint * intensity (rgb), dirt intensity
    vec4 streak;            // threshold, knee, first-pass step (texels), both ways
    vec4 streak_tint;       // tint * intensity (rgb)
    vec4 streak_dir;        // screen direction (xy)
    vec4 tonemap;           // operator, white point, lut size (0 none), lut contribution
    vec4 lut_space;         // 0 display / 1 scene log2, min ev, max ev, unused
    vec4 white_balance_r;   // white balance as a matrix on linear light, rows; .a of the first: grading enabled
    vec4 white_balance_g;
    vec4 white_balance_b;
    vec4 color_filter;      // filter * 2^post exposure (rgb), contrast
    vec4 lift;              // rgb, split balance
    vec4 inv_gamma;         // rgb
    vec4 gain;              // rgb
    vec4 split_shadows;     // rgb (0.5 neutral)
    vec4 split_highlights;  // rgb (0.5 neutral)
    vec4 mixer_r;           // channel mixer rows
    vec4 mixer_g;
    vec4 mixer_b;
    vec4 hue_sat_r;         // hue rotation and saturation, one matrix, rows
    vec4 hue_sat_g;
    vec4 hue_sat_b;
    vec4 accent;            // isolation, hue (turns), half range (turns)
    vec4 vignette;          // intensity, smoothness, roundness, enabled
    vec4 vignette_color;    // rgb, unused
    vec4 vignette_center;   // xy, unused
    vec4 grain;             // intensity, size (output pixels), luminance response, enabled
    vec4 chroma;            // displacement at the corner (uv), unused
    vec4 lens;              // distortion coefficient, scale
    vec4 radial;            // centre xy, strength, samples
    vec4 radial_lines;      // inner radius, line intensity, line density, line seed
    vec4 radial_line_color; // rgb, line start radius
    vec4 fxaa;              // subpixel, edge threshold, edge threshold min
    vec4 sharpen;           // strength
    vec4 ao;                // radius (m), intensity, bias (m), power
    vec4 ao_shape;          // samples, blur sharpness, fade start (m), fade end (m)
    vec4 ao_color;          // rgb occluded colour
    vec4 outline;           // half thickness (scene pixels), depth threshold, normal threshold, opacity
    vec4 outline_color;     // rgb
    vec4 outline_fade;      // fade start (m), fade end (m), depth softness, normal softness
    vec4 fog;               // mode (0 off, 1 linear, 2 exp, 3 exp2), density, start, end
    vec4 fog_color;         // rgb, max opacity
    vec4 fog_height;        // base (world y), falloff (1/m), density, sky amount
    vec4 fog_scatter;       // colour toward the light (rgb), amount
    vec4 fog_light;         // world direction toward the light (xyz), exponent
    vec4 stylise;           // block size (output pixels), dither, levels, palette count
    vec4 stylise_more;      // palette mode (0 nearest, 1 luminance ramp, 2 stepped ramp), scanlines, halftone, halftone size
    vec4 palette[32];       // rgb, display encoded
    vec4 fade;              // rgb display encoded, amount
    vec4 flash;             // rgb linear, amount
    vec4 color_blind;       // mode (0 off, 1 protan, 2 deutan, 3 tritan), strength, simulate
    vec4 dof;               // focus distance (m), CoC scale, max CoC (half-res texels), mode (0 lens, 1 tilt shift)
    vec4 dof_tilt;          // centre (uv y), half width (uv), unused
    vec4 motion;            // shutter fraction, samples, max length (uv of height)
    vec4 target;            // 1 when the target encodes sRGB itself, dither enabled, one step of the target (1 / levels)
} g;

const float PI = 3.14159265358979;

// The largest light the chain carries: the largest finite half float,
// so a value survives any half-float image the chain writes it to.
const float MAX_LIGHT = 65504.0;

// Scene light as the filters need it: never negative, never NaN, never
// infinite. Every pass that reads the bound scene goes through this (by
// way of `sane_sample`, which applies it before filtering), so
// one bad pixel from a shader upstream can neither spread through a blur
// nor turn black in a tone curve (infinity over infinity): +Inf is the
// brightest light there is, NaN and -Inf are no light.
vec3 sane(vec3 c) {
    return mix(clamp(c, vec3(0.0), vec3(MAX_LIGHT)), vec3(0.0), isnan(c));
}

// The scene at `uv` as the chain's linear, edge-clamped sampler filters
// it, with each of the four texels made sane before it is weighted. A
// hardware filter weights the texels before a shader can look at them,
// and some drivers multiply a texel by its zero weight, so a NaN or an
// infinite texel would otherwise reach every pixel whose footprint
// touches it, even exactly on a texel centre.
vec3 sane_sample(sampler2D image, vec2 uv) {
    ivec2 size = textureSize(image, 0);
    vec2 at = uv * vec2(size) - 0.5;
    vec2 base = floor(at);
    vec2 f = clamp(at - base, 0.0, 1.0);
    ivec2 low = clamp(ivec2(base), ivec2(0), size - 1);
    ivec2 high = clamp(ivec2(base) + 1, ivec2(0), size - 1);
    vec3 a = sane(texelFetch(image, low, 0).rgb);
    vec3 b = sane(texelFetch(image, ivec2(high.x, low.y), 0).rgb);
    vec3 c = sane(texelFetch(image, ivec2(low.x, high.y), 0).rgb);
    vec3 d = sane(texelFetch(image, high, 0).rgb);
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

float luminance(vec3 c) {
    return dot(c, vec3(0.2126, 0.7152, 0.0722));
}

vec3 srgb_encode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92, lessThan(c, vec3(0.0031308)));
}

vec3 srgb_decode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, lessThan(c, vec3(0.04045)));
}

// Interleaved gradient noise: a cheap screen-space pattern whose 3x3
// neighbourhoods are well distributed, which is what a blur or a dither
// that follows it needs.
float gradient_noise(vec2 pixel) {
    return fract(52.9829189 * fract(dot(pixel, vec2(0.06711056, 0.00583715))));
}

float hash12(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

vec3 hash32(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yxz + 33.33);
    return fract((p3.xxy + p3.yzz) * p3.zyx);
}

// View-space position of a depth sample. Depth is reversed: 1 at the
// near plane, 0 at the far plane, and exactly 0 where nothing was drawn.
vec3 view_position(vec2 uv, float depth) {
    vec4 v = g.inv_projection * vec4(uv * 2.0 - 1.0, depth, 1.0);
    return v.xyz / max(v.w, 1e-9);
}

// The view distance the occlusion images record for sky.
const float SKY_DISTANCE = 65504.0;

bool is_sky(float depth) {
    return depth <= 0.0;
}

// Whether the projection is orthographic. Its inverse then leaves w
// alone, so depth maps to view distance linearly and every pixel's ray is
// parallel to the view axis; a perspective inverse divides by depth.
bool orthographic() {
    return abs(g.inv_projection[2][3]) <= 1e-6 * abs(g.inv_projection[3][3]);
}

// The ray a pixel sees along, in view space: where it leaves the camera
// plane (z = 0) and its unit direction. Under perspective every ray starts
// at the eye; under an orthographic projection each starts at its own
// point of the plane and they run parallel.
void view_ray(vec2 uv, out vec3 origin, out vec3 direction) {
    vec3 near_point = view_position(uv, 1.0);
    vec3 along = view_position(uv, 0.5) - near_point;
    float length_along = length(along);
    direction = length_along > 1e-20 ? along / length_along : vec3(0.0, 0.0, -1.0);
    origin = abs(direction.z) > 1e-6 ? near_point - direction * (near_point.z / direction.z) : near_point;
}

// A value in [0, 1] carried through two 8-bit channels. Averaging packed
// pairs channel by channel and unpacking the result equals averaging the
// values, so bilinear taps over packed texels stay exact.
vec2 pack16(float v) {
    float scaled = clamp(v, 0.0, 1.0) * 255.0;
    float high = floor(scaled);
    return vec2(high / 255.0, scaled - high);
}

float unpack16(vec2 p) {
    return p.x + p.y / 255.0;
}

// The adapted exposure, in stops, as the 1x1 32-bit float image the
// metering chain leaves it in.
float metered_exposure(sampler2D image) {
    float stops = texelFetch(image, ivec2(0), 0).r;
    // Within the range metering can produce; a stray value cannot
    // overflow the multiplier.
    return exp2(clamp(stops, -64.0, 64.0));
}
