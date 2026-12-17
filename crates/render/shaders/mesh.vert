#version 450
// The mesh vertex stage. Variants: -DSKINNED blends up to four joints per
// vertex; -DOUTLINE pushes the vertex out along its normal into a hull;
// -DDEPTH_ONLY writes only what a shadow caster's fragment stage reads.
#include "common.glsl"

layout(location = 0) in vec3 in_position;
#ifndef DEPTH_ONLY
layout(location = 1) in vec3 in_normal;
layout(location = 2) in vec4 in_tangent;
#endif
layout(location = 3) in vec2 in_uv0;
#ifndef DEPTH_ONLY
layout(location = 4) in vec2 in_uv1;
#endif
layout(location = 5) in vec4 in_color;
#ifdef OUTLINE
layout(location = 6) in vec3 in_outline_normal;
#endif
#ifdef SKINNED
layout(location = 7) in uvec4 in_joints;
layout(location = 8) in vec4 in_weights;
#endif

#ifndef DEPTH_ONLY
layout(location = 0) out vec3 v_world;
layout(location = 1) out vec3 v_normal;
layout(location = 2) out vec4 v_tangent;
layout(location = 4) out vec2 v_uv1;
#endif
layout(location = 3) out vec2 v_uv0;
layout(location = 5) out vec4 v_color;
layout(location = 6) flat out vec4 v_tint;
layout(location = 7) flat out uint v_material;
#if !defined(OUTLINE) && !defined(DEPTH_ONLY)
// +1 when the rasteriser's idea of a front face is right for this
// instance in this view, -1 when a mirrored transform or a mirrored view
// has reversed it.
layout(location = 8) flat out float v_winding;
#endif

void main() {
    Instance inst = instances[draw_indices[gl_InstanceIndex]];
    PassData pass = passes[push.pass_index];
    Material m = load_material(inst.ids.x);

    vec4 local = vec4(in_position, 1.0);
#ifndef DEPTH_ONLY
    vec3 normal = in_normal;
    vec3 tangent = in_tangent.xyz;
#endif
#ifdef OUTLINE
    vec3 hull = in_outline_normal;
#endif
#ifdef SKINNED
    if (inst.ids.y != NO_JOINTS) {
        mat4 skin = in_weights.x * joints[inst.ids.y + in_joints.x]
                  + in_weights.y * joints[inst.ids.y + in_joints.y]
                  + in_weights.z * joints[inst.ids.y + in_joints.z]
                  + in_weights.w * joints[inst.ids.y + in_joints.w];
        local = skin * local;
        mat3 skin3 = mat3(skin);
#ifndef DEPTH_ONLY
        normal = skin3 * normal;
        tangent = skin3 * tangent;
#endif
#ifdef OUTLINE
        hull = skin3 * hull;
#endif
    }
#endif
    vec4 world = inst.model * vec4(local.xyz, 1.0);
    if ((m.kind.y & FLAG_SWAY) != 0u) {
        // Wind: a slow gust with a faster flutter on top, out of step
        // across the world, bending most where the weight is largest.
        float weight = 1.0;
        if ((m.kind.y & FLAG_SWAY_VERTEX_ALPHA) != 0u) {
            weight = in_color.a;
        } else if ((m.kind.y & FLAG_SWAY_HEIGHT) != 0u) {
            weight = clamp((local.y - m.outline_pixels.z) * m.outline_pixels.w, 0.0, 1.0);
            weight *= weight;
        }
        float amplitude = max(length(m.sway.xy), 1.0e-6);
        float phase = pass.params.x * m.sway.z * 6.2831853 - dot(world.xz, m.sway.xy / amplitude) * m.sway.w;
        float gust = sin(phase) * 0.7 + sin(phase * 2.31 + 1.7) * 0.3;
        world.xz += m.sway.xy * (gust * weight);
    }
#ifndef DEPTH_ONLY
    mat3 linear = mat3(inst.model);
    // The cofactor matrix transforms normals correctly under non-uniform
    // scale and mirrors, without an inverse.
    mat3 cofactor = mat3(cross(linear[1], linear[2]), cross(linear[2], linear[0]), cross(linear[0], linear[1]));
    float handed = determinant(linear) < 0.0 ? -1.0 : 1.0;
    vec3 world_normal = safe_normalize(cofactor * normal, vec3(0.0, 1.0, 0.0)) * handed;

#ifdef OUTLINE
    vec3 direction = (m.kind.y & FLAG_OUTLINE_SMOOTH) != 0u ? hull : normal;
    direction = safe_normalize(cofactor * direction, world_normal * handed) * handed;
    float width = m.outline.a;
    if ((m.kind.y & FLAG_OUTLINE_VERTEX_WIDTH) != 0u) {
        width *= in_color.a;
    }
    float depth = dot(world.xyz - pass.camera_position.xyz, pass.camera_forward.xyz);
    float pixels_per_metre = pass.camera_forward.w > 0.5 ? pass.camera_position.w / max(depth, 1.0e-4) : pass.camera_position.w;
    float pixels = width * pixels_per_metre;
    if (width > 0.0) {
        pixels = clamp(pixels, m.outline_pixels.x, m.outline_pixels.y);
    }
    world.xyz += direction * (pixels / pixels_per_metre);
#endif

    v_world = world.xyz;
    v_normal = world_normal;
    v_tangent = vec4(safe_normalize(linear * tangent, vec3(1.0, 0.0, 0.0)), in_tangent.w * handed);
#endif
    v_uv0 = transform_uv(m, in_uv0);
#ifndef DEPTH_ONLY
    v_uv1 = in_uv1;
#endif
    v_color = in_color;
    v_tint = inst.color;
    v_material = inst.ids.x;
#if !defined(OUTLINE) && !defined(DEPTH_ONLY)
    v_winding = pass.params.w > 0.5 ? -handed : handed;
#endif
    gl_Position = pass.view_projection * vec4(world.xyz, 1.0);
}
