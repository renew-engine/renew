// Circle of confusion shared by the depth-of-field passes.
//
// The radius is signed and measured in half-resolution texels: positive
// behind the plane in focus, negative in front of it. Between passes it
// is stored normalised to the largest radius, 0.5 being "in focus".

float coc_at(vec2 uv, float depth) {
    float largest = g.dof.z;
    if (g.dof.w > 0.5) {
        // Tilt shift: sharp inside a horizontal band, blurring with
        // distance above and below it, whatever the depth.
        float outside = abs(uv.y - g.dof_tilt.x) - g.dof_tilt.y;
        return largest * smoothstep(0.0, 0.3, outside);
    }
    // Sky is infinitely far: the thin-lens blur tends to its far limit.
    float z = is_sky(depth) ? 1.0e9 : -view_position(uv, depth).z;
    return clamp(g.dof.y * (1.0 - g.dof.x / max(z, 1e-4)), -largest, largest);
}

float coc_encode(float coc) {
    return clamp(coc / g.dof.z * 0.5 + 0.5, 0.0, 1.0);
}

float coc_decode(float stored) {
    return (stored * 2.0 - 1.0) * g.dof.z;
}
