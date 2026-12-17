#version 450
// Scene-referred light in, display-referred colour out: lens effects
// that resample the scene (radial blur, chromatic aberration), exposure,
// bloom, vignette, grading, tone mapping, the authored LUT, speed lines
// and the finish (grain onward). One pass, so a frame with only these
// effects is one draw.
#define GLOBALS_SET 3
#include "globals.glsl"
#include "finish.glsl"

SAMPLED(0, u_scene);
SAMPLED(1, u_bloom);    // bloom (and streaks), scene-referred light
SAMPLED(2, u_lut);      // slices of N by N, in rows of `lut_space.w`
SAMPLED(3, u_exposure); // 1x1 adapted exposure in stops (32-bit float)

layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in vec4 v_pass0; // last pass, exposure (0 manual, 1 metered), bloom on, view (0 picture, 1 raw, 2 glow)
layout(location = 2) flat in vec4 v_pass1;
layout(location = 0) out vec4 o_color;

vec3 scene_at(vec2 uv) {
    if (g.chroma.x <= 0.0) {
        return sane_sample(u_scene, uv);
    }
    // Lateral colour: a lens magnifies each wavelength a little
    // differently, more the further from the centre. The picture is
    // sampled along that spread through a three-band spectrum, so an
    // edge smears into a continuous fringe rather than three copies.
    vec2 c = uv * 2.0 - 1.0;
    vec2 shift = c * dot(c, c) * 0.5 * g.chroma.x;
    const int TAPS = 7;
    vec3 sum = vec3(0.0);
    vec3 total = vec3(0.0);
    for (int i = 0; i < TAPS; i++) {
        float t = float(i) / float(TAPS - 1);
        vec3 band = clamp(vec3(1.0 - 2.0 * t, 1.0 - abs(2.0 * t - 1.0), 2.0 * t - 1.0), 0.0, 1.0);
        sum += sane_sample(u_scene, uv + shift * (2.0 * t - 1.0)) * band;
        total += band;
    }
    return sum / total;
}

vec3 radial_scene(vec2 uv, vec2 pixel) {
    if (g.radial.z <= 0.0) {
        return scene_at(uv);
    }
    float aspect = g.screen.x * g.screen.w;
    vec2 to_pixel = uv - g.radial.xy;
    float distance_from_centre = length(to_pixel * vec2(aspect, 1.0));
    float mask = smoothstep(g.radial_lines.x, g.radial_lines.x + 0.35, distance_from_centre);
    int samples = int(clamp(g.radial.w, 2.0, 32.0));
    float jitter = gradient_noise(pixel);
    vec3 sum = vec3(0.0);
    for (int i = 0; i < samples; i++) {
        float t = (float(i) + jitter) / float(samples);
        sum += scene_at(uv - to_pixel * (g.radial.z * mask * t));
    }
    return sum / float(samples);
}

// Streaks pointing at the blur centre: noise that varies with angle and
// not with radius, thresholded into thin lines that thicken outward.
float speed_lines(vec2 uv) {
    float aspect = g.screen.x * g.screen.w;
    vec2 to_pixel = (uv - g.radial.xy) * vec2(aspect, 1.0);
    float radius = length(to_pixel);
    float angle = atan(to_pixel.y, to_pixel.x) / (2.0 * PI) + 0.5;
    float cells = max(floor(g.radial_lines.z), 1.0);
    float position = angle * cells;
    float cell = floor(position);
    float seed = g.radial_lines.w;
    float presence = hash12(vec2(mod(cell, cells), seed));
    float width = 0.12 + 0.3 * hash12(vec2(mod(cell, cells) + 71.0, seed));
    float across = abs(fract(position) - 0.5);
    float line = 1.0 - smoothstep(width * 0.5, width, across);
    float start = g.radial_line_color.a + 0.25 * hash12(vec2(mod(cell, cells) + 13.0, seed));
    float along = smoothstep(start, start + 0.25, radius);
    return line * along * step(0.45, presence);
}

// The chromatic adaptation the host built (see `white_balance_matrix`),
// one matrix on linear light.
vec3 white_balance(vec3 c) {
    return vec3(dot(c, g.white_balance_r.rgb), dot(c, g.white_balance_g.rgb), dot(c, g.white_balance_b.rgb));
}

vec3 soft_light(vec3 base, vec3 blend) {
    vec3 low = 2.0 * base * blend + base * base * (1.0 - 2.0 * blend);
    vec3 high = sqrt(base) * (2.0 * blend - 1.0) + 2.0 * base * (1.0 - blend);
    return mix(low, high, step(vec3(0.5), blend));
}

// Finite and signed: what may pass between grading steps whose
// parameters are the caller's.
vec3 bounded(vec3 c) {
    return mix(clamp(c, vec3(-MAX_LIGHT), vec3(MAX_LIGHT)), vec3(0.0), isnan(c));
}

// Scene-referred grading, in the order a colourist works: balance the
// light, set contrast around middle grey, tint, then shape the tonal
// ranges and finally saturation. Light is brought back into range after
// each step a large parameter could overflow, so no setting turns a pixel
// into NaN.
vec3 grade(vec3 c) {
    c = sane(white_balance(c));
    c = 0.18 * pow(max(c, 1e-10) / 0.18, vec3(g.color_filter.a));
    c = sane(c * g.color_filter.rgb);

    // Split toning works on a perceptual curve so "shadows" and
    // "highlights" mean what they look like.
    vec3 perceptual = pow(max(c, 0.0), vec3(1.0 / 2.2));
    float level = clamp(luminance(clamp(perceptual, 0.0, 1.0)) + g.lift.a, 0.0, 1.0);
    vec3 shadow_tint = mix(vec3(0.5), g.split_shadows.rgb, 1.0 - level);
    vec3 highlight_tint = mix(vec3(0.5), g.split_highlights.rgb, level);
    perceptual = soft_light(perceptual, shadow_tint);
    perceptual = soft_light(perceptual, highlight_tint);
    c = pow(max(perceptual, 0.0), vec3(2.2));

    c = vec3(dot(c, g.mixer_r.rgb), dot(c, g.mixer_g.rgb), dot(c, g.mixer_b.rgb));
    c = bounded(c * g.gain.rgb + g.lift.rgb);
    c = bounded(sign(c) * pow(abs(c), g.inv_gamma.rgb));
    c = vec3(dot(c, g.hue_sat_r.rgb), dot(c, g.hue_sat_g.rgb), dot(c, g.hue_sat_b.rgb));
    return sane(c);
}

vec3 tonemap_reinhard(vec3 c, float white) {
    return c * (1.0 + c / (white * white)) / (1.0 + c);
}

vec3 hable_curve(vec3 x) {
    const float A = 0.15, B = 0.50, C = 0.10, D = 0.20, E = 0.02, F = 0.30;
    return ((x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F)) - E / F;
}

// The curve takes scene light at twice its value (its usual exposure
// bias); `white` is scene light, so it is doubled the same way and lands
// exactly on display white.
vec3 tonemap_hable(vec3 c, float white) {
    return clamp(hable_curve(c * 2.0) / hable_curve(vec3(white * 2.0)), 0.0, 1.0);
}

// The fitted reference rendering and output transforms: into the wide
// working primaries, a rational curve, and back out.
vec3 tonemap_aces(vec3 c) {
    const mat3 input_matrix = mat3(
        0.59719, 0.07600, 0.02840,
        0.35458, 0.90834, 0.13383,
        0.04823, 0.01566, 0.83777);
    const mat3 output_matrix = mat3(
        1.60475, -0.10208, -0.00327,
        -0.53108, 1.10813, -0.07276,
        -0.07367, -0.00605, 1.07602);
    c = input_matrix * c;
    vec3 a = c * (c + 0.0245786) - 0.000090537;
    vec3 b = c * (0.983729 * c + 0.4329510) + 0.238081;
    return clamp(output_matrix * (a / b), 0.0, 1.0);
}

// AgX: a log encoding inside a rotated, desaturating set of primaries,
// then a sigmoid. Returns display-encoded values.
vec3 tonemap_agx_encoded(vec3 c) {
    const mat3 inset = mat3(
        0.842479062253094, 0.0423282422610123, 0.0423756549057051,
        0.0784335999999992, 0.878468636469772, 0.0784336,
        0.0792237451477643, 0.0791661274605434, 0.879142973793104);
    const mat3 outset = mat3(
        1.19687900512017, -0.0528968517574562, -0.0529716355144438,
        -0.0980208811401368, 1.15190312990417, -0.0980434501171241,
        -0.0990297440797205, -0.0989611768448433, 1.15107367264116);
    const float min_ev = -12.47393;
    const float max_ev = 4.026069;
    c = inset * c;
    c = clamp(log2(max(c, 1e-10)), min_ev, max_ev);
    c = (c - min_ev) / (max_ev - min_ev);
    vec3 x2 = c * c;
    vec3 x4 = x2 * x2;
    c = 15.5 * x4 * x2 - 40.14 * x4 * c + 31.96 * x4 - 6.868 * x2 * c + 0.4298 * x2 + 0.1191 * c - 0.00232;
    c = outset * c;
    // The curve's output is a 2.2 power encoding; re-encode it with the
    // piecewise sRGB curve the rest of the chain uses.
    return srgb_encode(pow(clamp(c, 0.0, 1.0), vec3(2.2)));
}

// The neutral operator: colours below the knee pass through untouched,
// so an authored base colour arrives on screen as authored; only the top
// is compressed, with a little desaturation toward the peak.
vec3 tonemap_neutral(vec3 c) {
    const float start = 0.8 - 0.04;
    const float desaturation = 0.15;
    float low = min(c.r, min(c.g, c.b));
    float offset = low < 0.08 ? low - 6.25 * low * low : 0.04;
    c -= offset;
    float peak = max(c.r, max(c.g, c.b));
    if (peak < start) {
        return c;
    }
    float d = 1.0 - start;
    float compressed = 1.0 - d * d / (peak + d - start);
    c *= compressed / peak;
    float blend = 1.0 - 1.0 / (desaturation * (peak - compressed) + 1.0);
    return mix(c, vec3(compressed), blend);
}

vec3 tonemap_encoded(vec3 c) {
    int operator = int(g.tonemap.x + 0.5);
    // Grading can push light past what the curves evaluate finitely.
    c = sane(c);
    if (operator == 1) {
        return srgb_encode(tonemap_reinhard(c, g.tonemap.y));
    } else if (operator == 2) {
        return srgb_encode(tonemap_hable(c, g.tonemap.y));
    } else if (operator == 3) {
        return srgb_encode(tonemap_aces(c));
    } else if (operator == 4) {
        return tonemap_agx_encoded(c);
    } else if (operator == 5) {
        return srgb_encode(tonemap_neutral(c));
    }
    return srgb_encode(c);
}

// The LUT is N slices, each N by N, laid out `per_row` to a row: red runs
// along a slice, green down it, blue picks the slice. Two slices are
// blended by hand.
vec2 lut_slice_uv(float slice, vec2 within, float n) {
    float per_row = max(g.lut_space.w, 1.0);
    float rows = ceil(n / per_row);
    vec2 tile = vec2(mod(slice, per_row), floor(slice / per_row));
    return (tile * n + within + 0.5) / vec2(per_row * n, rows * n);
}

vec3 lut_lookup(vec3 c) {
    float n = g.tonemap.z;
    c = clamp(c, 0.0, 1.0) * (n - 1.0);
    float slice0 = floor(c.b);
    float slice1 = min(slice0 + 1.0, n - 1.0);
    vec3 a = textureLod(u_lut, lut_slice_uv(slice0, c.rg, n), 0.0).rgb;
    vec3 b = textureLod(u_lut, lut_slice_uv(slice1, c.rg, n), 0.0).rgb;
    return mix(a, b, c.b - slice0);
}

// Radial lens distortion: a point is read from further out (barrel) or
// further in (pincushion) the further it is from the centre.
vec2 through_lens(vec2 uv) {
    if (g.lens.x == 0.0) {
        return uv;
    }
    vec2 c = uv * 2.0 - 1.0;
    return c * (1.0 + g.lens.x * dot(c, c)) * g.lens.y * 0.5 + 0.5;
}

void main() {
    vec2 pixel = gl_FragCoord.xy;
    if (v_pass0.w > 0.5 && v_pass0.w < 1.5) {
        // A view an earlier pass drew: shown as it is.
        o_color = chain_output(srgb_encode(sane_sample(u_scene, v_uv)), v_pass0.x > 0.5, pixel);
        return;
    }
    vec2 uv = through_lens(v_uv);
    vec3 c = radial_scene(uv, pixel);

    float exposure = v_pass0.y > 0.5 ? metered_exposure(u_exposure) : g.exposure.x;
    c *= exposure;
    if (v_pass0.w > 1.5) {
        c = vec3(0.0);
    }
    if (v_pass0.z > 0.5) {
        // Tint and intensity may take the glow past what its image holds.
        c += sane(textureLod(u_bloom, uv, 0.0).rgb);
    }
    c = sane(c);

    if (g.vignette.w > 0.5) {
        float aspect = g.screen.x * g.screen.w;
        vec2 d = abs(v_uv - g.vignette_center.xy) * g.vignette.x;
        d.x *= mix(1.0, aspect, g.vignette.z);
        float open = pow(clamp(1.0 - dot(d, d), 0.0, 1.0), g.vignette.y);
        c *= mix(g.vignette_color.rgb, vec3(1.0), open);
    }

    if (g.white_balance_r.a > 0.5) {
        c = grade(c);
    }

    vec3 encoded = tonemap_encoded(c);
    if (g.tonemap.z > 1.5) {
        vec3 looked;
        if (g.lut_space.x > 0.5) {
            // A scene-referred LUT is its own tone mapper: it is indexed
            // by exposure stops around middle grey.
            vec3 stops = log2(max(c, 1e-10) / 0.18);
            looked = lut_lookup((stops - g.lut_space.y) / (g.lut_space.z - g.lut_space.y));
        } else {
            looked = lut_lookup(encoded);
        }
        encoded = mix(encoded, looked, g.tonemap.w);
    }

    if (g.accent.x > 0.0) {
        // Colour isolation: every hue but the accent drains toward grey.
        float high = max(encoded.r, max(encoded.g, encoded.b));
        float low = min(encoded.r, min(encoded.g, encoded.b));
        float chroma = high - low;
        float hue = 0.0;
        if (chroma > 1e-4) {
            if (high == encoded.r) {
                hue = (encoded.g - encoded.b) / chroma;
            } else if (high == encoded.g) {
                hue = 2.0 + (encoded.b - encoded.r) / chroma;
            } else {
                hue = 4.0 + (encoded.r - encoded.g) / chroma;
            }
            hue = fract(hue / 6.0);
        }
        float away = abs(fract(hue - g.accent.y + 0.5) - 0.5);
        float kept = 1.0 - smoothstep(g.accent.z, g.accent.z * 2.0 + 1e-4, away);
        float grey = dot(encoded, vec3(0.299, 0.587, 0.114));
        encoded = mix(vec3(grey), encoded, mix(1.0 - g.accent.x, 1.0, kept));
    }

    if (g.radial_lines.y > 0.0) {
        encoded = mix(encoded, g.radial_line_color.rgb, speed_lines(v_uv) * g.radial_lines.y);
    }

    o_color = chain_output(encoded, v_pass0.x > 0.5, pixel);
}
