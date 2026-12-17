// Shared declarations of the scene renderer's shaders.
//
// Bind groups: set 0 is the scene (passes, instances, joints, materials,
// draw indices, and the frame's records of recently changed materials),
// set 1 a material's textures, set 2 the lighting environment. Every
// structure here mirrors a byte layout written in `src/gpu`.

struct PassData {
    mat4 view_projection;
    mat4 inverse_view_projection; // clip -> world offset from the camera (camera-relative)
    vec4 camera_position;   // xyz world, w = pixels per metre at one metre of depth
    vec4 camera_forward;    // xyz world unit, w = 1 for a perspective view, 0 for orthographic
    vec4 viewport;          // x, y, width, height in pixels
    vec4 params;            // x = time in seconds, y = globals index, z = diagnostic view,
                            // w = 1 when the view shows triangles with their winding reversed
};

struct Instance {
    mat4 model;
    vec4 color;
    uvec4 ids;              // x = material index (see load_material), y = first joint (0xFFFFFFFF: none), zw unused
};

struct Material {
    vec4 base_color;
    vec4 emissive_cutoff;   // rgb = emissive * strength, a = alpha cutoff
    vec4 pbr;               // metallic, roughness, normal scale, occlusion strength
    vec4 uv_matrix;         // uv' = (dot(uv, xy), dot(uv, zw)) + uv_offset.xy
    vec4 uv_offset;         // xy = offset, z = toon ambient strength, w = toon wrap
    uvec4 kind;             // x = shading model, y = flag bits, z = toon bands
    vec4 toon_thresholds;
    vec4 toon_levels;
    vec4 toon_shadow;       // rgb = shadow tint, a = shadow level
    vec4 toon_edges;        // band softness, rim threshold, rim softness, rim strength
    vec4 toon_rim;          // rgb = rim colour
    vec4 toon_specular;     // rgb = highlight colour * strength, a = size
    vec4 toon_specular2;    // x = highlight softness
    vec4 outline;           // rgb = colour (or x = darken factor, y = saturation), a = width in metres
    vec4 outline_pixels;    // x = minimum pixels, y = maximum pixels, z = sway base height, w = 1 / sway height range
    vec4 sway;              // xy = wind direction (world x, z) * amplitude, z = gusts per second, w = phase per metre
};

const uint SHADING_PBR = 0u;
const uint SHADING_TOON = 1u;
const uint SHADING_UNLIT = 2u;

const uint FLAG_ALPHA_MASK = 1u;
const uint FLAG_ALPHA_BLEND = 2u;
const uint FLAG_DOUBLE_SIDED = 4u;
const uint FLAG_FLAT = 8u;
const uint FLAG_VERTEX_COLORS = 16u;
const uint FLAG_RECEIVE_SHADOWS = 32u;
const uint FLAG_FOG = 64u;
const uint FLAG_NORMAL_MAP = 128u;
const uint FLAG_VERTEX_COLOR_SHADOW = 256u;
const uint FLAG_ADDITIVE = 512u;
const uint FLAG_PREMULTIPLIED = 1024u;
const uint FLAG_RIM_LIT_ONLY = 2048u;
const uint FLAG_OUTLINE_DARKEN = 4096u;
const uint FLAG_OUTLINE_SMOOTH = 8192u;
const uint FLAG_OUTLINE_VERTEX_WIDTH = 16384u;
const uint FLAG_DITHER = 32768u;
const uint FLAG_SWAY = 65536u;
const uint FLAG_SWAY_VERTEX_ALPHA = 131072u;
const uint FLAG_SWAY_HEIGHT = 262144u;

const uint NO_JOINTS = 0xFFFFFFFFu;

layout(push_constant) uniform Push {
    uint pass_index;
    uint draw_flags;        // bit 0: a billboard run that is added rather than blended
    uint unused1;
    uint unused2;
} push;

layout(std430, set = 0, binding = 0) readonly buffer Passes { PassData passes[]; };
layout(std430, set = 0, binding = 1) readonly buffer Instances { Instance instances[]; };
layout(std430, set = 0, binding = 2) readonly buffer Joints { mat4 joints[]; };
layout(std430, set = 0, binding = 3) readonly buffer Materials { Material materials[]; };
// Which instance record each drawn instance uses: a pass lists the
// records it draws here, so the records themselves are written once.
layout(std430, set = 0, binding = 4) readonly buffer DrawIndices { uint draw_indices[]; };
// Records of materials changed recently: they ride each frame's upload
// until they are folded into the table.
layout(std430, set = 0, binding = 5) readonly buffer MaterialOverrides { Material material_overrides[]; };

// Set in a material index that names a record of the frame's own stream.
const uint MATERIAL_OVERRIDE = 0x80000000u;

Material load_material(uint id) {
    if ((id & MATERIAL_OVERRIDE) != 0u) {
        return material_overrides[id & ~MATERIAL_OVERRIDE];
    }
    return materials[id];
}

vec2 transform_uv(Material m, vec2 uv) {
    return vec2(dot(uv, m.uv_matrix.xy), dot(uv, m.uv_matrix.zw)) + m.uv_offset.xy;
}

// Whether a fragment of the given alpha survives the material's holes:
// below the cutoff for a masked surface, or below a 4x4 ordered-dither
// threshold for a dithered one.
bool alpha_discards(Material m, float alpha, vec2 pixel) {
    uint flags = m.kind.y;
    if ((flags & FLAG_ALPHA_MASK) != 0u && alpha < m.emissive_cutoff.a) {
        return true;
    }
    if ((flags & FLAG_DITHER) != 0u) {
        const float thresholds[16] = float[16](0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0,
                                               3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
        ivec2 cell = ivec2(pixel) & 3;
        return alpha <= (thresholds[cell.y * 4 + cell.x] + 0.5) / 16.0;
    }
    return false;
}

// A unit vector along `v`, or `fallback` when `v` has no direction
// (zero, or not a number).
vec3 safe_normalize(vec3 v, vec3 fallback) {
    float squared = dot(v, v);
    return squared > 1.0e-24 && squared < 1.0e30 ? v * inversesqrt(squared) : fallback;
}

// `c`, or black when any channel is not a finite number: nothing that is
// not a colour reaches the scene target.
vec3 finite_color(vec3 c) {
    return any(isnan(c)) || any(isinf(c)) ? vec3(0.0) : c;
}

float luminance(vec3 c) {
    return dot(c, vec3(0.2126, 0.7152, 0.0722));
}

vec3 srgb_encode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), c));
}
