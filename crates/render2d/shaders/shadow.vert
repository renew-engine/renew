#version 450

// Occluder edges into the shadow map: one instance per edge, drawn once
// per quadrant of each shadow-casting light into a viewport one texel
// tall (that light's row) and a quarter of the map wide (that quadrant).
//
// In a quadrant the light looks along one axis with a 90 degree field:
// clip x is the lateral offset, clip w the distance along the axis, so
// a straight edge stays straight and rasterises exactly. Clip y spans
// the whole row, and clip z is the near distance, so the stored depth
// is near / distance and the depth test (greater wins, cleared to 0)
// keeps the nearest edge. Clipping drops whatever is behind the near
// distance or outside the quadrant.
//
// Instance layout (32 bytes):
//   0  vec4  edge start x, y and end x, y (world units)
//   1  vec4  casting rule (0 = always, 1 = only when the light is
//            behind the edge), outward normal x, y, unused

layout(location = 0) in vec4 edge_points;
layout(location = 1) in vec4 edge_rule;

layout(push_constant) uniform Light {
    vec4 light;  // position x, y, quadrant (0..3), near distance
} pc;

void main() {
    // Endpoint and side per vertex: two triangles over the row.
    const vec2 select[6] = vec2[](
        vec2(0.0, 1.0),
        vec2(1.0, 1.0),
        vec2(0.0, -1.0),
        vec2(1.0, 1.0),
        vec2(1.0, -1.0),
        vec2(0.0, -1.0)
    );
    vec2 pick = select[gl_VertexIndex];
    vec2 a = edge_points.xy;
    vec2 b = edge_points.zw;
    vec2 light = pc.light.xy;
    if (edge_rule.x > 0.5) {
        // A self-lit occluder: only edges facing away from the light
        // cast, so the shadow starts at the far side of the body.
        vec2 middle = (a + b) * 0.5;
        if (dot(edge_rule.yz, light - middle) >= 0.0) {
            gl_Position = vec4(0.0, 0.0, 0.0, 0.0);
            return;
        }
    }
    vec2 d = (pick.x > 0.5 ? b : a) - light;
    int quadrant = int(pc.light.z + 0.5);
    float fwd;
    float lat;
    if (quadrant == 0) { fwd = d.x; lat = d.y; }
    else if (quadrant == 1) { fwd = d.y; lat = -d.x; }
    else if (quadrant == 2) { fwd = -d.x; lat = -d.y; }
    else { fwd = -d.y; lat = d.x; }
    gl_Position = vec4(lat, pick.y * fwd, pc.light.w, fwd);
}
