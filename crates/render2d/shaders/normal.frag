#version 450

// The normal pass: where a lit sprite or tile covers, the world-space
// normal its normal map gives, for the light pass to read.
//
// Output, blended premultiplied by coverage like any sprite:
//   r, g  the normal's x and y in world space (y down), mapped to 0..1
//   b     1 where a normal map supplied the normal, 0 where the
//         texture has none (the light pass then skips the N.L term)
//   a     coverage
// The light pass divides by alpha to undo the premultiply and rebuilds
// z from x and y (the normal faces the viewer, so z >= 0).
//
// Normal maps are tangent space with +Y up (the common convention):
// the texture's v axis runs down the image, so its "up" is -v. A
// texture without a normal map binds a one-texel map whose alpha is 0,
// which is what marks "no map" in the b channel.

layout(set = 0, binding = 0) uniform sampler2DArray albedo;
layout(set = 0, binding = 1) uniform sampler2DArray normal_map;

layout(location = 0) in vec2 vertex_uv;
layout(location = 1) in vec4 vertex_tint;
layout(location = 2) flat in vec4 vertex_effect;
layout(location = 3) flat in vec2 vertex_smear;
layout(location = 4) flat in vec2 vertex_uv_lo;
layout(location = 5) flat in vec2 vertex_uv_hi;
layout(location = 6) flat in vec4 vertex_screen;
layout(location = 7) flat in vec4 vertex_frame;

layout(location = 0) out vec4 fragment_normal;

void main() {
    vec3 at = vec3(vertex_uv, vertex_effect.w);
    vec2 dx = dFdx(vertex_uv);
    vec2 dy = dFdy(vertex_uv);
    float coverage = textureGrad(albedo, at, dx, dy).a * vertex_tint.a;
    vec4 encoded = textureGrad(normal_map, at, dx, dy);
    float mapped = encoded.a;
    vec3 n = encoded.xyz * 2.0 - 1.0;
    vec2 tangent = vertex_frame.xy;
    vec2 down = vertex_frame.zw;
    vec3 world = vec3(tangent * n.x - down * n.y, n.z);
    float len = length(world);
    world = len > 0.0 ? world / len : vec3(0.0, 0.0, 1.0);
    // Where there is no map the normal faces the viewer.
    vec2 xy = mapped > 0.5 ? world.xy : vec2(0.0);
    fragment_normal = vec4((xy * 0.5 + 0.5) * coverage, mapped * coverage, coverage);
}
