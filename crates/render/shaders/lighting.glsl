// The lighting environment (bind group 2) and what is computed from it:
// sky colour, ambient light, fog, and shadow lookups.

struct Globals {
    vec4 sun_direction;      // xyz = unit vector towards the sun, w = 1 when there is a sun
    vec4 sun_color;          // rgb = colour * illuminance, w = shadow strength
    vec4 shadow_tint;        // rgb = colour of fully shadowed sunlight, w = cascade count
    vec4 cascade_far;        // view depth at which each cascade ends
    vec4 shadow_bias;        // constant (texels), slope (texels), normal offset (texels), filter radius (texels)
    vec4 shadow_fade;        // x = depth where the fade starts, y = 1 / fade length, z = sun atlas texel in uv, w = local atlas texel in uv
    mat4 cascade_matrix[4];  // world -> atlas uv (xy) and reversed depth (z)
    vec4 cascade_rect[4];    // atlas uv bounds of each cascade's tile: min xy, max zw
    vec4 cascade_scale[4];   // x = world metres per texel, y = world metres of the depth range
    vec4 ambient[9];         // irradiance polynomial, see ambient_light()
    vec4 fog_color;          // rgb, a = maximum opacity
    vec4 fog_params;         // x = mode (0 off, 1 linear, 2 exp, 3 exp squared), y = start, z = end, w = density
    vec4 fog_height;         // x = 1 when enabled, y = base height, z = falloff per metre, w = density
    vec4 fog_sun;            // rgb = sun scatter colour, a = 1 when the sky is fogged
    vec4 cluster;            // x = z scale, y = z bias, z = 1 when logarithmic, w = ambient intensity
    uvec4 bases;             // x = first cluster cell, y = first cluster index, z = first light record, w unused
    vec4 sky_zenith;         // rgb, a = mode (0 colour, 1 gradient, 2 cube, 3 panorama)
    vec4 sky_horizon;        // rgb, a = horizon sharpness
    vec4 sky_ground;         // rgb, a = intensity
    vec4 sky_sun;            // x = cos of the disc radius, y = disc intensity, z = glow, w = rotation about +Y
};

struct Light {
    vec4 position_range;     // xyz world, w = range
    vec4 color_kind;         // rgb = colour * intensity, w = 0 point, 1 spot
    vec4 direction_cos;      // xyz = unit spot axis, w = cos of the outer half angle
    vec4 cone_shadow;        // x = 1 / (cos inner - cos outer), y = first shadow view (-1: none), z = shadow strength, w unused
};

struct ShadowView {
    mat4 matrix;             // world -> atlas uv (xy), reversed depth (z), w
    vec4 rect;               // atlas uv bounds: min xy, max zw
    vec4 params;             // x = constant bias (texels), y = normal offset (texels), z = filter radius (texels), w = uv per texel
};

layout(std430, set = 2, binding = 0) readonly buffer GlobalsBuffer { Globals globals[]; };
layout(std430, set = 2, binding = 1) readonly buffer Lights { Light lights[]; };
layout(std430, set = 2, binding = 2) readonly buffer ClusterCells { uint cluster_cells[]; };
layout(std430, set = 2, binding = 3) readonly buffer ClusterIndices { uint cluster_indices[]; };
layout(std430, set = 2, binding = 4) readonly buffer ShadowViews { ShadowView shadow_views[]; };
layout(set = 2, binding = 5) uniform sampler2DShadow sun_shadow_map;
layout(set = 2, binding = 6) uniform sampler2DShadow local_shadow_map;
layout(set = 2, binding = 7) uniform samplerCube sky_cube;
layout(set = 2, binding = 8) uniform sampler2D sky_panorama;

const float PI = 3.14159265358979;
const uvec3 CLUSTER_DIMS = uvec3(16u, 9u, 24u);

vec3 rotate_y(vec3 v, float angle) {
    float s = sin(angle);
    float c = cos(angle);
    return vec3(c * v.x + s * v.z, v.y, -s * v.x + c * v.z);
}

// The sky seen along `direction`; `blur` in 0..1 softens it (rough reflections).
vec3 sky_color(Globals g, vec3 direction, float blur, bool with_sun) {
    uint mode = uint(g.sky_zenith.a + 0.5);
    if (mode == 0u) {
        return g.sky_zenith.rgb;
    }
    if (mode == 2u) {
        vec3 d = rotate_y(direction, g.sky_sun.w);
        float levels = float(textureQueryLevels(sky_cube) - 1);
        return textureLod(sky_cube, d, blur * levels).rgb * g.sky_ground.a;
    }
    if (mode == 3u) {
        vec3 d = rotate_y(direction, g.sky_sun.w);
        vec2 uv = vec2(atan(d.x, -d.z) / (2.0 * PI) + 0.5, acos(clamp(d.y, -1.0, 1.0)) / PI);
        float levels = float(textureQueryLevels(sky_panorama) - 1);
        return textureLod(sky_panorama, uv, blur * levels).rgb * g.sky_ground.a;
    }
    float height = direction.y;
    float sharpness = mix(max(g.sky_horizon.a, 0.01), 1.0, blur);
    vec3 color;
    if (height >= 0.0) {
        color = mix(g.sky_horizon.rgb, g.sky_zenith.rgb, 1.0 - pow(1.0 - height, sharpness));
    } else {
        color = mix(g.sky_horizon.rgb, g.sky_ground.rgb, 1.0 - pow(1.0 + height, sharpness * 4.0 * (1.0 - blur) + 1.0));
    }
    if (with_sun && g.sun_direction.w > 0.5 && g.sky_sun.y > 0.0) {
        float toward = dot(direction, g.sun_direction.xyz);
        float edge = max(fwidth(toward), 1.0e-5);
        float disc = smoothstep(g.sky_sun.x - edge, g.sky_sun.x + edge, toward);
        float glow = pow(max(toward, 0.0), 48.0) * g.sky_sun.z + pow(max(toward, 0.0), 6.0) * g.sky_sun.z * 0.15;
        color += g.sun_color.rgb * (disc * g.sky_sun.y + glow);
    }
    return color;
}

// Ambient light arriving at a surface facing `n`, already divided by pi
// (what a white diffuse surface shows). The nine coefficients are a
// quadratic polynomial in the normal.
vec3 ambient_light(Globals g, vec3 n) {
    vec3 e = g.ambient[0].rgb
        + g.ambient[1].rgb * n.y + g.ambient[2].rgb * n.z + g.ambient[3].rgb * n.x
        + g.ambient[4].rgb * (n.x * n.y) + g.ambient[5].rgb * (n.y * n.z)
        + g.ambient[6].rgb * (3.0 * n.z * n.z - 1.0)
        + g.ambient[7].rgb * (n.x * n.z) + g.ambient[8].rgb * (n.x * n.x - n.y * n.y);
    return max(e, vec3(0.0)) * g.cluster.w;
}

// How much of `color` remains after fog between the camera and a point
// `distance` metres away along `direction` (unit, from the camera), as
// (fog colour, fog amount).
vec4 fog_between(Globals g, vec3 camera, vec3 direction, float distance) {
    uint mode = uint(g.fog_params.x + 0.5);
    float amount = 0.0;
    float beyond = max(distance - g.fog_params.y, 0.0);
    if (mode == 1u) {
        amount = clamp(beyond / max(g.fog_params.z - g.fog_params.y, 1.0e-4), 0.0, 1.0);
    } else if (mode == 2u) {
        amount = 1.0 - exp(-g.fog_params.w * beyond);
    } else if (mode == 3u) {
        float x = g.fog_params.w * beyond;
        amount = 1.0 - exp(-x * x);
    }
    if (g.fog_height.x > 0.5) {
        // Density falls off exponentially above the base height and is
        // constant below it. The path is split at the base: the part
        // below it counts at full density, and the part above it is the
        // integral of exp(-falloff * height) over the heights it crosses,
        // divided by how fast it climbs. Both stay finite however high
        // the camera is or however far the path reaches.
        float falloff = max(g.fog_height.z, 1.0e-4);
        float y0 = camera.y - g.fog_height.y;
        float y1 = y0 + direction.y * distance;
        float lo = min(y0, y1);
        float hi = max(y0, y1);
        float span = falloff * (hi - lo);
        float weighted;
        if (span > 1.0e-3) {
            float below = clamp(-lo / (hi - lo), 0.0, 1.0) * distance;
            float above = (exp(-falloff * max(lo, 0.0)) - exp(-falloff * max(hi, 0.0))) / span * distance;
            weighted = below + above;
        } else {
            // A level path: one height along all of it.
            weighted = distance * exp(-falloff * max(0.5 * (lo + hi), 0.0));
        }
        float depth = g.fog_height.w * weighted;
        amount = 1.0 - (1.0 - amount) * exp(-max(depth, 0.0));
    }
    amount = min(amount, g.fog_color.a);
    vec3 color = g.fog_color.rgb;
    if (g.sun_direction.w > 0.5) {
        color += g.fog_sun.rgb * pow(max(dot(direction, g.sun_direction.xyz), 0.0), 8.0);
    }
    return vec4(color, amount);
}

float gradient_noise(vec2 pixel) {
    return fract(52.9829189 * fract(dot(pixel, vec2(0.06711056, 0.00583715))));
}

// A point of a golden-angle spiral disc: tap `index` of `count`, rotated by `turn`.
vec2 disc_tap(int index, int count, float turn) {
    float radius = sqrt((float(index) + 0.5) / float(count));
    float angle = float(index) * 2.39996323 + turn;
    return vec2(cos(angle), sin(angle)) * radius;
}

float filtered_shadow(sampler2DShadow map, vec3 coord, vec4 rect, float radius_uv, float texel_uv, vec2 pixel, int taps) {
    float turn = gradient_noise(pixel) * 2.0 * PI;
    vec2 low = rect.xy + texel_uv * 0.5;
    vec2 high = rect.zw - texel_uv * 0.5;
    float lit = 0.0;
    for (int i = 0; i < taps; ++i) {
        vec2 uv = clamp(coord.xy + disc_tap(i, taps, turn) * radius_uv, low, high);
        lit += texture(map, vec3(uv, coord.z));
    }
    return lit / float(taps);
}

float cascade_visibility(Globals g, int index, vec3 world, vec3 normal, float n_dot_l, vec2 pixel) {
    float texel_world = g.cascade_scale[index].x;
    float slope = clamp(sqrt(max(1.0 - n_dot_l * n_dot_l, 0.0)) / max(n_dot_l, 0.05), 0.0, 8.0);
    vec3 offset_world = world + normal * (g.shadow_bias.z * texel_world * clamp(1.0 - n_dot_l, 0.1, 1.0));
    vec4 coord = g.cascade_matrix[index] * vec4(offset_world, 1.0);
    // Reversed depth: nearer the sun is larger, so the bias is added.
    coord.z += (g.shadow_bias.x + g.shadow_bias.y * slope) * texel_world / max(g.cascade_scale[index].y, 1.0e-4);
    if (coord.z >= 1.0) {
        return 1.0;
    }
    float radius = max(g.shadow_bias.w, 0.5) * g.shadow_fade.z;
    return filtered_shadow(sun_shadow_map, coord.xyz, g.cascade_rect[index], radius, g.shadow_fade.z, pixel, 16);
}

// The fraction of sunlight reaching a point, 0..1 (before strength and tint).
float sun_visibility(Globals g, vec3 world, vec3 normal, float view_depth, vec2 pixel) {
    int count = int(g.shadow_tint.w + 0.5);
    if (count == 0) {
        return 1.0;
    }
    int index = count;
    for (int i = 0; i < count; ++i) {
        if (view_depth < g.cascade_far[i]) {
            index = i;
            break;
        }
    }
    if (index >= count) {
        return 1.0;
    }
    float n_dot_l = max(dot(normal, g.sun_direction.xyz), 0.0);
    float lit = cascade_visibility(g, index, world, normal, n_dot_l, pixel);
    // Blend into the next cascade over the last tenth of this one, so
    // the change of resolution is not a visible line.
    float start = index == 0 ? 0.0 : g.cascade_far[index - 1];
    float band = (g.cascade_far[index] - start) * 0.1;
    float blend = clamp((view_depth - (g.cascade_far[index] - band)) / max(band, 1.0e-4), 0.0, 1.0);
    if (blend > 0.0 && index + 1 < count) {
        lit = mix(lit, cascade_visibility(g, index + 1, world, normal, n_dot_l, pixel), blend);
    }
    float fade = clamp((view_depth - g.shadow_fade.x) * g.shadow_fade.y, 0.0, 1.0);
    return mix(lit, 1.0, fade);
}

// The fraction of a local light reaching a point, 0..1.
float local_visibility(Light light, vec3 world, vec3 normal, vec3 to_light, float distance, vec2 pixel) {
    int first = int(light.cone_shadow.y);
    if (first < 0) {
        return 1.0;
    }
    int view = first;
    if (light.color_kind.w < 0.5) {
        vec3 d = -to_light;
        vec3 a = abs(d);
        if (a.x >= a.y && a.x >= a.z) {
            view += d.x < 0.0 ? 1 : 0;
        } else if (a.y >= a.z) {
            view += d.y < 0.0 ? 3 : 2;
        } else {
            view += d.z < 0.0 ? 5 : 4;
        }
    }
    ShadowView sv = shadow_views[view];
    // One texel covers more of the world the further it is from the light.
    float texel_world = sv.params.w * distance * 2.0 / max(sv.rect.z - sv.rect.x, 1.0e-6);
    float n_dot_l = max(dot(normal, to_light), 0.0);
    vec3 offset_world = world + normal * (sv.params.y * texel_world * clamp(1.0 - n_dot_l, 0.1, 1.0)) + to_light * (sv.params.x * texel_world);
    vec4 coord = sv.matrix * vec4(offset_world, 1.0);
    if (coord.w <= 0.0) {
        return 1.0;
    }
    coord.xyz /= coord.w;
    float lit = filtered_shadow(local_shadow_map, coord.xyz, sv.rect, max(sv.params.z, 0.5) * sv.params.w, sv.params.w, pixel, 8);
    return mix(1.0, lit, light.cone_shadow.z);
}
