#version 450

// A mesh drawn many times: per-vertex position and coordinate from slot
// 0, a per-instance tint from slot 1, a per-instance placement from a
// storage buffer indexed by gl_InstanceIndex, a uniform block shared
// with the fragment stage, and push constants shared with it too.
layout(location = 0) in vec2 position;
layout(location = 1) in vec2 texcoord;
layout(location = 2) in vec4 instance_tint;

layout(set = 0, binding = 0) uniform Globals {
    vec4 scale_offset; // xy: scale, zw: offset, applied last
    vec4 tint;
} globals;

struct Instance {
    vec4 offset_scale; // xy: offset, zw: scale
};

layout(std430, set = 0, binding = 1) readonly buffer Instances {
    Instance items[];
} instances;

layout(push_constant) uniform Push {
    vec4 color;
    vec4 shift;
} push;

layout(location = 0) out vec2 uv;
layout(location = 1) out vec4 tint;

void main() {
    Instance instance = instances.items[gl_InstanceIndex];
    vec2 placed = position * instance.offset_scale.zw + instance.offset_scale.xy + push.shift.xy;
    placed = placed * globals.scale_offset.xy + globals.scale_offset.zw;
    uv = texcoord;
    tint = instance_tint;
    gl_Position = vec4(placed, 0.5, 1.0);
}
