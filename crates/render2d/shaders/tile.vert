#version 450

// Tile layers: one instance per non-empty cell in view, gathered from
// the chunks in row-major order, placed by the layer's grid and textured
// from the tile table. Animation is a per-frame table of which tile each
// animated tile shows now, so animating rebuilds no chunk.
//
// Instance layout (12 bytes): the cell (two i32), then the cell word:
// tile index + 1 in the low 29 bits (0 never reaches the stream),
// FLIP_H = bit 31, FLIP_V = bit 30, FLIP_D = bit 29.
//
// Every table index is bounded by the table's length: an instance built
// against a larger atlas than the one bound draws nothing rather than
// reading past the table.

layout(location = 0) in ivec2 instance_cell;
layout(location = 1) in uint instance_word;

layout(std140, set = 1, binding = 0) uniform Layer {
    vec4 clip_x;   // a, c, tx, snap
    vec4 clip_y;   // b, d, ty, unused
    vec4 target;   // viewport origin x, y, size w, h (target pixels)
    vec4 axes;     // world step per cell along x (xy) and along y (zw)
    vec4 cell;     // cell w, h, texel scale, stagger axis (0 none, 1 x, 2 y)
    vec4 stagger;  // shifted parity (0 or 1), shift x, y, unused
    vec4 origin;   // layer origin x, y, tile offset x, y
    vec4 tint;     // premultiplied
    vec4 misc;     // lit, 1 / atlas width, 1 / atlas height, unused
} layer;

struct TileInfo {
    vec4 rect;    // atlas texels: x, y, width, height
    vec4 extra;   // array layer, animation slot + 1 (0 = still), unused, unused
};

layout(std430, set = 1, binding = 1) readonly buffer Tiles {
    TileInfo tiles[];
};

layout(std430, set = 1, binding = 2) readonly buffer Frames {
    uint frames[];
};

layout(location = 0) out vec2 vertex_uv;
layout(location = 1) out vec4 vertex_tint;
layout(location = 2) flat out vec4 vertex_effect;
layout(location = 3) flat out vec2 vertex_smear;
layout(location = 4) flat out vec2 vertex_uv_lo;
layout(location = 5) flat out vec2 vertex_uv_hi;
layout(location = 6) flat out vec4 vertex_screen;
layout(location = 7) flat out vec4 vertex_frame;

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

    uint count = uint(tiles.length());
    uint index = (instance_word & 0x1FFFFFFFu) - 1u;
    if (index >= count) {
        // Outside the clip volume: nothing of this instance rasterises.
        gl_Position = vec4(0.0, 0.0, 2.0, 1.0);
        vertex_uv = vec2(0.0);
        vertex_tint = vec4(0.0);
        vertex_effect = vec4(0.0);
        vertex_smear = vec2(0.0);
        vertex_uv_lo = vec2(0.0);
        vertex_uv_hi = vec2(0.0);
        vertex_screen = vec4(0.0);
        vertex_frame = vec4(0.0);
        return;
    }
    TileInfo info = tiles[index];
    uint slot = uint(info.extra.y);
    if (slot > 0u && slot - 1u < uint(frames.length())) {
        uint shown = frames[slot - 1u];
        if (shown < count) {
            info = tiles[shown];
        }
    }
    bool flip_h = (instance_word & 0x80000000u) != 0u;
    bool flip_v = (instance_word & 0x40000000u) != 0u;
    bool flip_d = (instance_word & 0x20000000u) != 0u;

    ivec2 cell = instance_cell;
    vec2 position = layer.origin.xy + float(cell.x) * layer.axes.xy + float(cell.y) * layer.axes.zw;
    int axis = int(layer.cell.w + 0.5);
    int parity = int(layer.stagger.x + 0.5);
    if ((axis == 1 && (cell.x & 1) == parity) || (axis == 2 && (cell.y & 1) == parity)) {
        position += layer.stagger.yz;
    }

    // The drawn tile: the atlas rectangle at the layer's texel scale,
    // its two sides swapped by a diagonal flip, standing on the bottom
    // of its cell (taller tiles reach up, as editors draw them).
    vec2 size = info.rect.zw * layer.cell.z;
    if (flip_d) {
        size = size.yx;
    }
    vec2 quad_min = position + vec2(0.0, layer.cell.y - size.y) + layer.origin.zw;
    vec2 world = quad_min + corner * size;

    // Flips act on the drawn corner first, then the diagonal transposes:
    // a quarter turn clockwise is FLIP_D with FLIP_H.
    vec2 st = vec2(flip_h ? 1.0 - corner.x : corner.x, flip_v ? 1.0 - corner.y : corner.y);
    if (flip_d) {
        st = st.yx;
    }
    vec2 inv_atlas = layer.misc.yz;
    vertex_uv = (info.rect.xy + st * info.rect.zw) * inv_atlas;

    vec2 clip = vec2(
        layer.clip_x.x * world.x + layer.clip_x.y * world.y + layer.clip_x.z,
        layer.clip_y.x * world.x + layer.clip_y.y * world.y + layer.clip_y.z);
    if (layer.clip_x.w > 0.5) {
        vec2 half_size = layer.target.zw * 0.5;
        vec2 anchor_world = quad_min;
        vec2 anchor_clip = vec2(
            layer.clip_x.x * anchor_world.x + layer.clip_x.y * anchor_world.y + layer.clip_x.z,
            layer.clip_y.x * anchor_world.x + layer.clip_y.y * anchor_world.y + layer.clip_y.z);
        vec2 anchor = (anchor_clip + 1.0) * half_size;
        clip += (floor(anchor + 0.5) - anchor) / half_size;
    }
    gl_Position = vec4(clip, 0.0, 1.0);

    vertex_tint = layer.tint;
    vertex_effect = vec4(1.0, 0.0, layer.misc.x, info.extra.x);
    vertex_smear = vec2(0.0);
    vertex_uv_lo = info.rect.xy * inv_atlas;
    vertex_uv_hi = (info.rect.xy + info.rect.zw) * inv_atlas;
    vertex_screen = vec4(layer.target.xy, 1.0 / layer.target.zw);
    // Where the texture's u and v grow, in world directions.
    vec2 u_dir = flip_d ? vec2(0.0, flip_v ? -1.0 : 1.0) : vec2(flip_h ? -1.0 : 1.0, 0.0);
    vec2 v_dir = flip_d ? vec2(flip_h ? -1.0 : 1.0, 0.0) : vec2(0.0, flip_v ? -1.0 : 1.0);
    vertex_frame = vec4(u_dir, v_dir);
}
