#version 450

// One light's contribution to one light-buffer pixel: distance falloff,
// the cone, the normal buffer's N.L where a normal map supplied the
// normal, and the shadow map.
//
// The shadow map holds, per shadow-casting light, one row of four
// quadrants. In each quadrant the light looks along one axis through a
// 90 degree, one-dimensional perspective: a texel stores near / distance
// along that axis to the nearest occluder edge (0 where nothing is).
// Quadrant 0 looks along +x, 1 along +y, 2 along -x, 3 along -y, and
// the lateral coordinate grows with the angle in each, so the row runs
// around the light continuously and filtering across a quadrant seam
// reads the right neighbours.

layout(set = 0, binding = 0) uniform sampler2D normal_buffer;
layout(set = 0, binding = 1) uniform sampler2DShadow shadow_map;

layout(push_constant) uniform View {
    vec4 clip_x;
    vec4 clip_y;
    vec4 target;  // light buffer size w, h
    vec4 shadow;  // texels per quadrant, rows, near distance as a fraction of the radius, unused
} view;

layout(location = 0) in vec2 vertex_world;
layout(location = 1) flat in vec4 vertex_position;
layout(location = 2) flat in vec4 vertex_color;
layout(location = 3) flat in vec4 vertex_cone;
layout(location = 4) flat in vec4 vertex_shadow;

layout(location = 0) out vec4 fragment_light;

float shadow_term(vec2 d) {
    float fwd;
    float lat;
    float quadrant;
    if (abs(d.x) >= abs(d.y)) {
        if (d.x >= 0.0) { quadrant = 0.0; fwd = d.x; lat = d.y; }
        else { quadrant = 2.0; fwd = -d.x; lat = -d.y; }
    } else {
        if (d.y >= 0.0) { quadrant = 1.0; fwd = d.y; lat = -d.x; }
        else { quadrant = 3.0; fwd = -d.y; lat = d.x; }
    }
    float near = view.shadow.z * vertex_position.z;
    if (fwd <= near) {
        return 1.0;
    }
    float res = view.shadow.x;
    float width = res * 4.0;
    float u = clamp(lat / fwd, -1.0, 1.0);
    float x = (quadrant + u * 0.5 + 0.5) * res;
    float v = (vertex_shadow.x + 0.5) / view.shadow.y;
    float reference = near / fwd;
    float softness = vertex_shadow.y;
    if (softness <= 0.0) {
        return textureLod(shadow_map, vec3(x / width, v, reference), 0.0);
    }
    // Seven taps across the softness, each a two-texel hardware compare:
    // the penumbra widens with distance from the light, as an area
    // light's does.
    // The sampler repeats across the row, so taps past either end of the
    // row read its other end: the row runs once around the light.
    float step_texels = softness / 3.0;
    float sum = 0.0;
    for (int i = -3; i <= 3; ++i) {
        float tx = x + float(i) * step_texels;
        sum += textureLod(shadow_map, vec3(tx / width, v, reference), 0.0);
    }
    return sum / 7.0;
}

// N.L against the normal buffer, 1 where no normal map supplied the
// normal: `to_light` points from the surface toward the light.
float diffuse_term(vec3 to_light) {
    vec4 encoded = texelFetch(normal_buffer, ivec2(gl_FragCoord.xy), 0);
    if (encoded.a <= 0.0) {
        return 1.0;
    }
    vec2 xy = (encoded.rg / encoded.a) * 2.0 - 1.0;
    float mapped = clamp(encoded.b / encoded.a, 0.0, 1.0);
    vec3 n = vec3(xy, sqrt(max(0.0, 1.0 - dot(xy, xy))));
    vec3 l = dot(to_light, to_light) > 0.0 ? normalize(to_light) : vec3(0.0, 0.0, 1.0);
    return mix(1.0, max(dot(n, l), 0.0), mapped);
}

void main() {
    if (vertex_cone.z < -2.5) {
        // Directional: no falloff, no cone, no shadow; the light travels
        // along the cone direction and falls from the given height.
        float sun = diffuse_term(vec3(-vertex_cone.xy, vertex_shadow.z));
        fragment_light = vec4(vertex_color.rgb * sun, 0.0);
        return;
    }
    vec2 d = vertex_world - vertex_position.xy;
    float dist = length(d);
    float radius = vertex_position.z;
    if (dist >= radius) {
        discard;
    }
    float inner = vertex_position.w;
    float t = clamp((dist - inner) / max(radius - inner, 1e-6), 0.0, 1.0);
    float attenuation = pow(1.0 - t, vertex_color.w);

    float cone = 1.0;
    if (vertex_cone.z > -1.5) {
        vec2 dir = dist > 0.0 ? d / dist : vertex_cone.xy;
        float c = dot(dir, vertex_cone.xy);
        cone = smoothstep(vertex_cone.z, max(vertex_cone.w, vertex_cone.z + 1e-4), c);
    }

    float diffuse = diffuse_term(vec3(-d, vertex_shadow.z));

    float shadow = 1.0;
    if (vertex_shadow.x >= 0.0) {
        shadow = mix(1.0, shadow_term(d), vertex_shadow.w);
    }
    fragment_light = vec4(vertex_color.rgb * (attenuation * cone * diffuse * shadow), 0.0);
}
