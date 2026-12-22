#version 450

// World-space sprites: the same quad expansion as sprite.vert, but the
// four corners arrive in world units and the view's affine map turns
// them into clip space, so one record serves any camera.
//
// Instance layout (one vertex buffer at instance rate, 88 bytes), in
// the order `scene.rs` packs it:
//   0..3  vec2  corners a, b, c, d (local top-left, top-right,
//               bottom-left, bottom-right), world units
//   4, 5  vec2  UV at corner a and at corner d
//   6     vec4  premultiplied tint
//   7     vec4  saturation, flash, lit (0 or 1), texture array layer
//   8     vec2  smear, UV units

layout(location = 0) in vec2 instance_corner_a;
layout(location = 1) in vec2 instance_corner_b;
layout(location = 2) in vec2 instance_corner_c;
layout(location = 3) in vec2 instance_corner_d;
layout(location = 4) in vec2 instance_uv0;
layout(location = 5) in vec2 instance_uv1;
layout(location = 6) in vec4 instance_tint;
layout(location = 7) in vec4 instance_effect;
layout(location = 8) in vec2 instance_smear;

// The view: world to clip as two rows of an affine map, then where the
// view sits in the target. `clip_x.w` is the pixel-snap switch.
layout(push_constant) uniform View {
    vec4 clip_x;  // a, c, tx, snap
    vec4 clip_y;  // b, d, ty, unused
    vec4 target;  // viewport origin x, y and size w, h, target pixels
    vec4 extra;   // unused
} view;

layout(location = 0) out vec2 vertex_uv;
layout(location = 1) out vec4 vertex_tint;
layout(location = 2) flat out vec4 vertex_effect;
layout(location = 3) flat out vec2 vertex_smear;
layout(location = 4) flat out vec2 vertex_uv_lo;
layout(location = 5) flat out vec2 vertex_uv_hi;
layout(location = 6) flat out vec4 vertex_screen;
layout(location = 7) flat out vec4 vertex_frame;

vec2 to_clip(vec2 world) {
    return vec2(
        view.clip_x.x * world.x + view.clip_x.y * world.y + view.clip_x.z,
        view.clip_y.x * world.x + view.clip_y.y * world.y + view.clip_y.z);
}

void main() {
    const vec2 select[6] = vec2[](
        vec2(0.0, 0.0),
        vec2(1.0, 0.0),
        vec2(0.0, 1.0),
        vec2(1.0, 0.0),
        vec2(1.0, 1.0),
        vec2(0.0, 1.0)
    );
    vec2 corner = select[gl_VertexIndex];
    vec2 top = mix(instance_corner_a, instance_corner_b, corner.x);
    vec2 bottom = mix(instance_corner_c, instance_corner_d, corner.x);
    vec2 clip = to_clip(mix(top, bottom, corner.y));
    if (view.clip_x.w > 0.5) {
        // Snap the sprite, not each corner: corner a moves to the
        // nearest whole target pixel and the others move with it, so
        // the sprite keeps its drawn size while it stops shimmering.
        vec2 half_size = view.target.zw * 0.5;
        vec2 anchor = (to_clip(instance_corner_a) + 1.0) * half_size;
        vec2 delta = (floor(anchor + 0.5) - anchor) / half_size;
        clip += delta;
    }
    gl_Position = vec4(clip, 0.0, 1.0);
    vertex_uv = mix(instance_uv0, instance_uv1, corner);
    vertex_tint = instance_tint;
    vertex_effect = instance_effect;
    vertex_smear = instance_smear;
    vec2 half_smear = abs(instance_smear) * 0.5;
    vertex_uv_lo = min(instance_uv0, instance_uv1) + half_smear;
    vertex_uv_hi = max(instance_uv0, instance_uv1) - half_smear;
    vertex_screen = vec4(view.target.xy, 1.0 / view.target.zw);
    // The world directions in which the texture's u and v grow: the
    // drawn x and y edges, reversed on an axis a flip reversed. The
    // normal pass turns tangent-space normals into world normals with
    // them, so a turned or mirrored sprite is lit from the right side.
    vec2 edge_u = instance_corner_b - instance_corner_a;
    vec2 edge_v = instance_corner_c - instance_corner_a;
    float su = instance_uv1.x >= instance_uv0.x ? 1.0 : -1.0;
    float sv = instance_uv1.y >= instance_uv0.y ? 1.0 : -1.0;
    vec2 tangent = dot(edge_u, edge_u) > 0.0 ? normalize(edge_u) * su : vec2(1.0, 0.0);
    vec2 bitangent = dot(edge_v, edge_v) > 0.0 ? normalize(edge_v) * sv : vec2(0.0, 1.0);
    vertex_frame = vec4(tangent, bitangent);
}
