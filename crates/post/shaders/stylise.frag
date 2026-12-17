#version 450
// Stylisation of the finished picture: blocks (pixelation), ordered
// dithering, reduction to a number of levels or to a palette, a
// halftone screen and scanlines. Always the last pass.
#define GLOBALS_SET 1
#include "globals.glsl"
#include "finish.glsl"

SAMPLED(0, u_source);

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

// The 4x4 ordered-dither matrix: thresholds spread so that every 2x2
// block already covers the range evenly.
float bayer(vec2 cell) {
    const float pattern[16] = float[16](
        0.0, 8.0, 2.0, 10.0,
        12.0, 4.0, 14.0, 6.0,
        3.0, 11.0, 1.0, 9.0,
        15.0, 7.0, 13.0, 5.0);
    int x = int(mod(cell.x, 4.0));
    int y = int(mod(cell.y, 4.0));
    return (pattern[y * 4 + x] + 0.5) / 16.0 - 0.5;
}

float luma(vec3 c) {
    return dot(c, vec3(0.299, 0.587, 0.114));
}

vec3 to_palette(vec3 c, float threshold) {
    int count = int(g.stylise.w + 0.5);
    int mode = int(g.stylise_more.x + 0.5);
    float spread = g.stylise.y / float(count);
    if (mode == 0) {
        // Nearest colour, the dither pushing a pixel toward one
        // neighbour or the other. Differences are weighted the way the
        // eye weighs the channels.
        vec3 wanted = c + threshold * spread * 2.0;
        int best = 0;
        float best_distance = 1.0e9;
        for (int i = 0; i < count; i++) {
            vec3 difference = (g.palette[i].rgb - wanted) * vec3(0.55, 0.77, 0.33);
            float distance_squared = dot(difference, difference);
            if (distance_squared < best_distance) {
                best_distance = distance_squared;
                best = i;
            }
        }
        return g.palette[best].rgb;
    }
    float level = clamp(luma(c) + threshold * spread, 0.0, 1.0);
    if (mode == 1) {
        float position = level * float(count - 1);
        int index = int(min(floor(position), float(count - 2)));
        index = max(index, 0);
        return mix(g.palette[index].rgb, g.palette[min(index + 1, count - 1)].rgb, position - float(index));
    }
    return g.palette[int(min(floor(level * float(count)), float(count - 1)))].rgb;
}

// The mean of one block of the picture (a whole number of output
// pixels), from a grid of filtered taps: a block shows its average, not
// whatever one pixel at its centre happened to be.
vec3 block_mean(vec2 cell, float block) {
    if (block <= 1.0) {
        return textureLod(u_source, (cell + 0.5) * g.screen.zw, 0.0).rgb;
    }
    // Up to four taps a side, each a bilinear average of four pixels.
    int taps = int(clamp(ceil(block * 0.5), 1.0, 4.0));
    vec3 sum = vec3(0.0);
    for (int j = 0; j < taps; j++) {
        for (int i = 0; i < taps; i++) {
            vec2 at = (cell + (vec2(i, j) + 0.5) / float(taps)) * block;
            sum += textureLod(u_source, at * g.screen.zw, 0.0).rgb;
        }
    }
    return sum / float(taps * taps);
}

void main() {
    vec2 pixel = gl_FragCoord.xy;
    float block = g.stylise.x;
    vec2 cell = floor(pixel / block);
    // Grain belongs to the picture being stylised, so it is quantised
    // with it rather than laid over the palette.
    vec3 c = film_grain(block_mean(cell, block), (cell + 0.5) * block);
    float threshold = bayer(cell);

    if (g.stylise.z >= 2.0) {
        float steps = g.stylise.z - 1.0;
        c = floor(c * steps + 0.5 + threshold * g.stylise.y) / steps;
    }
    if (g.stylise.w >= 1.0) {
        c = to_palette(c, threshold);
    }

    if (g.stylise_more.z > 0.0) {
        // Halftone: a 45-degree screen of dots that grow as the picture
        // darkens, printed dark on a lightened ground.
        float size = g.stylise_more.w;
        vec2 screen = mat2(0.70710678, -0.70710678, 0.70710678, 0.70710678) * pixel / size;
        float from_centre = length(fract(screen) - 0.5);
        float radius = sqrt(clamp(1.0 - luma(c), 0.0, 1.0)) * 0.72;
        float edge = 0.75 / size;
        float dot_mask = 1.0 - smoothstep(radius - edge, radius + edge, from_centre);
        vec3 printed = mix(mix(c, vec3(1.0), 0.45), c * 0.3, dot_mask);
        c = mix(c, printed, g.stylise_more.z);
    }

    if (g.stylise_more.y > 0.0) {
        float thickness = max(floor(g.frame.z * 2.0 + 0.5), 1.0);
        float line = mod(floor(pixel.y / thickness), 2.0);
        c *= 1.0 - g.stylise_more.y * line;
    }

    o_color = vec4(finish_grained(clamp(c, 0.0, 1.0), pixel), 1.0);
}
