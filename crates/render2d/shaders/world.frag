#version 450

// The world path's colour stage: the same sampling, smear, saturation
// and flash as sprite.frag, from one layer of a texture array, then
// multiplied by the light buffer where the sprite is lit.
//
// Compiled twice: as world.frag.spv with the light buffer at set 1 (the
// sprite pipelines) and as tile.frag.spv with -DLIGHT_SET=2 (the tile
// pipelines, whose set 1 holds the tile tables).

#ifndef LIGHT_SET
#define LIGHT_SET 1
#endif

layout(set = 0, binding = 0) uniform sampler2DArray albedo;
layout(set = LIGHT_SET, binding = 0) uniform sampler2D light_buffer;

layout(location = 0) in vec2 vertex_uv;
layout(location = 1) in vec4 vertex_tint;
layout(location = 2) flat in vec4 vertex_effect;
layout(location = 3) flat in vec2 vertex_smear;
layout(location = 4) flat in vec2 vertex_uv_lo;
layout(location = 5) flat in vec2 vertex_uv_hi;
layout(location = 6) flat in vec4 vertex_screen;
layout(location = 7) flat in vec4 vertex_frame;

layout(location = 0) out vec4 fragment_color;

// The UV footprint of this pixel, taken once in uniform control flow so
// every sample below, branch or not, picks the mip level a zoomed-out
// camera needs. A texture with one level samples level 0 regardless,
// exactly as an explicit level 0 would.
vec2 uv_dx;
vec2 uv_dy;

vec4 premultiplied_at(vec2 uv) {
    vec4 authored = textureGrad(albedo, vec3(uv, vertex_effect.w), uv_dx, uv_dy);
    return vec4(authored.rgb * authored.a, authored.a);
}

// A tap outside the sprite's own source counts as transparent, so a
// smear never reads a neighbour.
vec4 tap(vec2 uv) {
    if (all(greaterThanEqual(uv, vertex_uv_lo)) && all(lessThan(uv, vertex_uv_hi))) {
        return premultiplied_at(uv);
    }
    return vec4(0.0);
}

void main() {
    uv_dx = dFdx(vertex_uv);
    uv_dy = dFdy(vertex_uv);
    vec4 premultiplied;
    if (vertex_smear == vec2(0.0)) {
        premultiplied = premultiplied_at(vertex_uv);
    } else {
        vec4 t0 = tap(vertex_uv + vertex_smear * (0.0 / 7.0 - 0.5));
        vec4 t1 = tap(vertex_uv + vertex_smear * (1.0 / 7.0 - 0.5));
        vec4 t2 = tap(vertex_uv + vertex_smear * (2.0 / 7.0 - 0.5));
        vec4 t3 = tap(vertex_uv + vertex_smear * (3.0 / 7.0 - 0.5));
        vec4 t4 = tap(vertex_uv + vertex_smear * (4.0 / 7.0 - 0.5));
        vec4 t5 = tap(vertex_uv + vertex_smear * (5.0 / 7.0 - 0.5));
        vec4 t6 = tap(vertex_uv + vertex_smear * (6.0 / 7.0 - 0.5));
        vec4 t7 = tap(vertex_uv + vertex_smear * (7.0 / 7.0 - 0.5));
        premultiplied = (((t0 + t1) + (t2 + t3)) + ((t4 + t5) + (t6 + t7))) * 0.125;
    }
    float luma = dot(premultiplied.rgb, vec3(0.2126, 0.7152, 0.0722));
    vec3 rgb = premultiplied.rgb + (vec3(luma) - premultiplied.rgb) * (1.0 - vertex_effect.x);
    rgb = rgb + (vec3(premultiplied.a) - rgb) * vertex_effect.y;
    if (vertex_effect.z > 0.0) {
        // The light buffer covers the view, so the pixel's place in the
        // view is its place in the buffer, whatever the buffer's size.
        vec2 uv = (gl_FragCoord.xy - vertex_screen.xy) * vertex_screen.zw;
        vec3 light = textureLod(light_buffer, uv, 0.0).rgb;
        rgb *= mix(vec3(1.0), max(light, vec3(0.0)), vertex_effect.z);
    }
    fragment_color = vec4(rgb, premultiplied.a) * vertex_tint;
}
