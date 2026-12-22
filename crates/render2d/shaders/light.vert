#version 450

// One instance per light: a world-space square around it, wide enough
// for its radius, drawn additively into the light buffer.
//
// Instance layout (64 bytes), as `light.rs` packs it:
//   0  vec4  position x, y, radius, inner radius (world units)
//   1  vec4  colour times intensity (linear), falloff exponent
//   2  vec4  cone direction x, y, cos(outer half angle), cos(inner half
//            angle); a point light carries cos(outer) = -2, a directional
//            light -3 (and covers the whole buffer)
//   3  vec4  shadow-map row (-1 = no shadows), softness in shadow-map
//            texels, height above the plane, shadow strength 0..1

layout(location = 0) in vec4 light_position;
layout(location = 1) in vec4 light_color;
layout(location = 2) in vec4 light_cone;
layout(location = 3) in vec4 light_shadow;

layout(push_constant) uniform View {
    vec4 clip_x;  // a, c, tx, unused
    vec4 clip_y;  // b, d, ty, unused
    vec4 target;  // light buffer size w, h, unused, unused
    vec4 shadow;  // texels per quadrant, rows, near fraction of the radius, unused
} view;

layout(location = 0) out vec2 vertex_world;
layout(location = 1) flat out vec4 vertex_position;
layout(location = 2) flat out vec4 vertex_color;
layout(location = 3) flat out vec4 vertex_cone;
layout(location = 4) flat out vec4 vertex_shadow;

void main() {
    const vec2 select[6] = vec2[](
        vec2(-1.0, -1.0),
        vec2(1.0, -1.0),
        vec2(-1.0, 1.0),
        vec2(1.0, -1.0),
        vec2(1.0, 1.0),
        vec2(-1.0, 1.0)
    );
    vec2 world = light_position.xy + select[gl_VertexIndex] * light_position.z;
    if (light_cone.z < -2.5) {
        // A directional light covers the whole buffer and has no place.
        world = vec2(0.0);
        gl_Position = vec4(select[gl_VertexIndex], 0.0, 1.0);
    } else {
        gl_Position = vec4(
            view.clip_x.x * world.x + view.clip_x.y * world.y + view.clip_x.z,
            view.clip_y.x * world.x + view.clip_y.y * world.y + view.clip_y.z,
            0.0, 1.0);
    }
    vertex_world = world;
    vertex_position = light_position;
    vertex_color = light_color;
    vertex_cone = light_cone;
    vertex_shadow = light_shadow;
}
