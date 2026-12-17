// Fog along a pixel's view ray, from where the ray leaves the camera
// (`origin`, view space) to a view-space point: a distance term and an
// optional layer that thickens toward a height. Returns how much of the
// fog colour replaces the scene, 0 to max opacity. Measuring from the
// ray's own origin keeps an orthographic view's fog flat: there every ray
// is parallel and starts on the camera plane, not at one eye point.
float fog_amount(vec3 origin, vec3 view_point) {
    int mode = int(g.fog.x + 0.5);
    if (mode == 0) {
        return 0.0;
    }
    float distance_to = length(view_point - origin);
    float through = max(distance_to - g.fog.z, 0.0);
    float amount;
    if (mode == 1) {
        amount = clamp(through / (g.fog.w - g.fog.z), 0.0, 1.0);
    } else if (mode == 2) {
        amount = 1.0 - exp(-g.fog.y * through);
    } else {
        float thickness = g.fog.y * through;
        amount = 1.0 - exp(-thickness * thickness);
    }
    if (g.fog_height.z > 0.0) {
        // Density falls off exponentially with height, so the optical
        // depth along the ray has a closed form.
        vec3 start = (g.inv_view * vec4(origin, 1.0)).xyz;
        vec3 ray = (g.inv_view * vec4(view_point, 1.0)).xyz - start;
        float falloff = g.fog_height.y;
        float climb = clamp(falloff * ray.y, -60.0, 60.0);
        float along = abs(climb) > 1e-4 ? (1.0 - exp(-climb)) / climb : 1.0;
        float at_start = exp(clamp(-falloff * (start.y - g.fog_height.x), -60.0, 20.0));
        float depth = g.fog_height.z * at_start * along * distance_to;
        amount = 1.0 - (1.0 - amount) * exp(-depth);
    }
    return min(amount, g.fog_color.a);
}

// The fog's colour along a view-space ray direction: its own, shifting
// toward the scatter colour as the ray turns toward the light — the glow
// of a low sun through mist.
vec3 fog_color_toward(vec3 direction) {
    if (g.fog_scatter.a <= 0.0) {
        return g.fog_color.rgb;
    }
    vec3 ray = normalize(mat3(g.inv_view) * direction);
    float facing = pow(max(dot(ray, g.fog_light.xyz), 0.0), g.fog_light.w);
    return mix(g.fog_color.rgb, g.fog_scatter.rgb, facing * g.fog_scatter.a);
}

// Fog for a pixel, as colour and amount: sky is treated as very far
// along its view ray and receives only the configured share.
vec4 fog_for_pixel(vec2 uv, float depth) {
    vec3 origin;
    vec3 direction;
    view_ray(uv, origin, direction);
    if (is_sky(depth)) {
        if (g.fog_height.w <= 0.0) {
            return vec4(0.0);
        }
        vec3 far_point = origin + direction * 1.0e5;
        return vec4(fog_color_toward(direction), fog_amount(origin, far_point) * g.fog_height.w);
    }
    vec3 point = view_position(uv, depth);
    return vec4(fog_color_toward(direction), fog_amount(origin, point));
}
