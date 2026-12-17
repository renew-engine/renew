#version 450
// The surface fragment stage: physically based, cel and unlit shading
// under the sun, clustered local lights, ambient light, shadows and fog.
#include "common.glsl"
#include "lighting.glsl"

layout(set = 1, binding = 0) uniform sampler2D base_color_map;
layout(set = 1, binding = 1) uniform sampler2D metallic_roughness_map;
layout(set = 1, binding = 2) uniform sampler2D normal_map;
layout(set = 1, binding = 3) uniform sampler2D occlusion_map;
layout(set = 1, binding = 4) uniform sampler2D emissive_map;

layout(location = 0) in vec3 v_world;
layout(location = 1) in vec3 v_normal;
layout(location = 2) in vec4 v_tangent;
layout(location = 3) in vec2 v_uv0;
layout(location = 4) in vec2 v_uv1;
layout(location = 5) in vec4 v_color;
layout(location = 6) flat in vec4 v_tint;
layout(location = 7) flat in uint v_material;
layout(location = 8) flat in float v_winding;

layout(location = 0) out vec4 out_color;

struct Surface {
    vec3 base;
    vec3 n;
    vec3 v;
    float metallic;
    float roughness;
    float n_dot_v;
    vec3 f0;
    vec3 diffuse;
    vec3 energy;        // multiple-scattering compensation
};

// Scale and bias of the environment's specular response (an analytic fit
// of the pre-integrated term).
vec2 environment_response(float roughness, float n_dot_v) {
    const vec4 c0 = vec4(-1.0, -0.0275, -0.572, 0.022);
    const vec4 c1 = vec4(1.0, 0.0425, 1.04, -0.04);
    vec4 r = roughness * c0 + c1;
    float a004 = min(r.x * r.x, exp2(-9.28 * n_dot_v)) * r.x + r.y;
    return vec2(-1.04, 1.04) * a004 + r.zw;
}

// One light's contribution through the microfacet model. `radiance` is
// the light arriving at the surface.
vec3 pbr_light(Surface s, vec3 l, vec3 radiance) {
    float n_dot_l = max(dot(s.n, l), 0.0);
    if (n_dot_l <= 0.0) {
        return vec3(0.0);
    }
    vec3 h = normalize(s.v + l);
    float n_dot_h = max(dot(s.n, h), 0.0);
    float l_dot_h = max(dot(l, h), 0.0);
    float a = s.roughness * s.roughness;
    float a2 = a * a;
    float d_term = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    float distribution = a2 / (PI * d_term * d_term);
    float visibility = 0.5 / max(n_dot_l * sqrt(s.n_dot_v * s.n_dot_v * (1.0 - a2) + a2)
                                 + s.n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2), 1.0e-5);
    vec3 fresnel = s.f0 + (1.0 - s.f0) * pow(1.0 - l_dot_h, 5.0);
    // Light colours are stated so that a white diffuse surface facing a
    // light of strength one shows one: the 1/pi of the diffuse term is
    // folded into the light, so the specular term carries a pi.
    vec3 specular = fresnel * (distribution * visibility * PI) * s.energy;
    vec3 diffuse = s.diffuse * (1.0 - fresnel);
    return (diffuse + specular) * radiance * n_dot_l;
}

// The band ramp: 0 in shadow, 1 in the brightest band.
float toon_ramp(Material m, float amount) {
    uint bands = m.kind.z;
    float soft = m.toon_edges.x;
    if (bands == 0u) {
        return clamp(amount, 0.0, 1.0);
    }
    float level = 0.0;
    for (uint i = 0u; i < bands; ++i) {
        level = mix(level, m.toon_levels[i], smoothstep(m.toon_thresholds[i] - soft, m.toon_thresholds[i] + soft, amount));
    }
    return level;
}

float distance_falloff(float distance, float range) {
    float ratio = distance / max(range, 1.0e-4);
    float window = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
    return window * window / max(distance * distance, 1.0e-4);
}

void main() {
    PassData pass = passes[push.pass_index];
    Globals g = globals[uint(pass.params.y + 0.5)];
    Material m = load_material(v_material);
    uint flags = m.kind.y;
    uint model = m.kind.x;

    vec4 base = m.base_color * v_tint * texture(base_color_map, v_uv0);
    if ((flags & FLAG_VERTEX_COLORS) != 0u) {
        base *= v_color;
    }
    if (alpha_discards(m, base.a, gl_FragCoord.xy)) {
        discard;
    }

    vec3 to_camera = pass.camera_position.xyz - v_world;
    float distance_to_camera = length(to_camera);
    vec3 v = pass.camera_forward.w > 0.5 ? to_camera / max(distance_to_camera, 1.0e-6) : -pass.camera_forward.xyz;
    float view_depth = dot(-to_camera, pass.camera_forward.xyz);

    // The true front of the surface: the rasteriser's answer, corrected
    // for instances and views that reverse the winding.
    bool front = gl_FrontFacing == (v_winding > 0.0);
    bool back_face = (flags & FLAG_DOUBLE_SIDED) != 0u && !front;
    vec3 geometric = safe_normalize(v_normal, vec3(0.0, 1.0, 0.0));
    vec3 n = geometric;
    if ((flags & FLAG_FLAT) != 0u) {
        n = safe_normalize(cross(dFdy(v_world), dFdx(v_world)), geometric);
        if (dot(n, v) < 0.0) {
            n = -n;
        }
        geometric = n;
        back_face = false;
    } else if ((flags & FLAG_NORMAL_MAP) != 0u) {
        // The frame is built from the unflipped normal, so a back face
        // is the exact mirror image of its front.
        vec3 t = safe_normalize(v_tangent.xyz - n * dot(n, v_tangent.xyz), vec3(1.0, 0.0, 0.0));
        vec3 b = cross(n, t) * v_tangent.w;
        vec3 tn = texture(normal_map, v_uv0).xyz * 2.0 - 1.0;
        tn.xy *= m.pbr.z;
        n = safe_normalize(t * tn.x + b * tn.y + n * tn.z, geometric);
    }
    if (back_face) {
        n = -n;
        geometric = -geometric;
    }

    // Diagnostic views (see `DebugView`): 0 is the ordinary picture.
    uint debug_view = uint(pass.params.z + 0.5);
    uint debug_lights = 0u;
    if (debug_view == 5u) {
        base.rgb = vec3(0.5);
    }

    vec3 emissive = m.emissive_cutoff.rgb * texture(emissive_map, v_uv0).rgb;
    vec3 color;
    if (model == SHADING_UNLIT) {
        color = base.rgb + emissive;
    } else {
        float occlusion = mix(1.0, texture(occlusion_map, v_uv0).r, m.pbr.w);
        vec3 ambient = ambient_light(g, n) * occlusion;
        float sun_lit = 1.0;
        if (g.sun_direction.w > 0.5 && (flags & FLAG_RECEIVE_SHADOWS) != 0u) {
            sun_lit = sun_visibility(g, v_world, geometric, view_depth, gl_FragCoord.xy);
        }
        // Shadowed sunlight keeps `shadow_tint` of its colour and is
        // only as dark as the strength says.
        vec3 sun_scale = mix(vec3(1.0), mix(g.shadow_tint.rgb, vec3(1.0), sun_lit), g.sun_color.w);

        // The cluster this fragment falls in.
        vec2 tile_f = (gl_FragCoord.xy - pass.viewport.xy) / pass.viewport.zw * vec2(CLUSTER_DIMS.xy);
        uvec2 tile = uvec2(clamp(tile_f, vec2(0.0), vec2(CLUSTER_DIMS.xy) - 1.0));
        float slice_f = (g.cluster.z > 0.5 ? log2(max(view_depth, 1.0e-6)) : view_depth) * g.cluster.x + g.cluster.y;
        uint slice = uint(clamp(slice_f, 0.0, float(CLUSTER_DIMS.z) - 1.0));
        uint cell = g.bases.x + tile.x + tile.y * CLUSTER_DIMS.x + slice * CLUSTER_DIMS.x * CLUSTER_DIMS.y;
        uint first = cluster_cells[cell * 2u];
        uint count = cluster_cells[cell * 2u + 1u];
        debug_lights = count;

        if (model == SHADING_PBR) {
            vec4 mr = texture(metallic_roughness_map, v_uv0);
            Surface s;
            s.base = base.rgb;
            s.n = n;
            s.v = v;
            s.metallic = clamp(m.pbr.x * mr.b, 0.0, 1.0);
            s.roughness = clamp(m.pbr.y * mr.g, 0.045, 1.0);
            s.n_dot_v = clamp(dot(n, v), 1.0e-4, 1.0);
            s.f0 = mix(vec3(0.04), base.rgb, s.metallic);
            s.diffuse = base.rgb * (1.0 - s.metallic);
            vec2 response = environment_response(s.roughness, s.n_dot_v);
            s.energy = 1.0 + s.f0 * (1.0 / max(response.x + response.y, 1.0e-3) - 1.0);

            // Ambient: diffuse irradiance plus the environment seen in
            // the reflection, blurred with roughness.
            vec3 r = reflect(-v, n);
            vec3 reflected = mix(sky_color(g, r, s.roughness, false) * g.cluster.w, ambient_light(g, r), s.roughness * s.roughness);
            float horizon = clamp(1.0 + dot(r, geometric), 0.0, 1.0);
            vec3 specular_ambient = reflected * (s.f0 * response.x + response.y) * occlusion * horizon * horizon;
            color = ambient * s.diffuse + specular_ambient;

            if (g.sun_direction.w > 0.5) {
                color += pbr_light(s, g.sun_direction.xyz, g.sun_color.rgb * sun_scale);
            }
            for (uint i = 0u; i < count; ++i) {
                Light light = lights[g.bases.z + cluster_indices[g.bases.y + first + i]];
                vec3 to_light = light.position_range.xyz - v_world;
                float distance = length(to_light);
                if (distance >= light.position_range.w) {
                    continue;
                }
                vec3 l = to_light / max(distance, 1.0e-5);
                float strength = distance_falloff(distance, light.position_range.w);
                if (light.color_kind.w > 0.5) {
                    float along = dot(-l, light.direction_cos.xyz);
                    float cone = clamp((along - light.direction_cos.w) * light.cone_shadow.x, 0.0, 1.0);
                    strength *= cone * cone * (3.0 - 2.0 * cone);
                }
                if (strength <= 0.0) {
                    continue;
                }
                if ((flags & FLAG_RECEIVE_SHADOWS) != 0u) {
                    strength *= local_visibility(light, v_world, geometric, l, distance, gl_FragCoord.xy);
                }
                color += pbr_light(s, l, light.color_kind.rgb * strength);
            }
        } else {
            // Cel shading.
            float wrap = m.uv_offset.w;
            float soft = m.toon_edges.x;
            vec3 tone = m.toon_shadow.rgb * m.toon_shadow.a;
            float lit_side = 0.0;
            color = base.rgb * ambient * m.uv_offset.z;
            if (g.sun_direction.w > 0.5) {
                float n_dot_l = dot(n, g.sun_direction.xyz);
                float amount = clamp((n_dot_l + wrap) / (1.0 + wrap), 0.0, 1.0) * mix(1.0, sun_lit, g.sun_color.w);
                if ((flags & FLAG_VERTEX_COLOR_SHADOW) != 0u) {
                    amount = clamp(amount + v_color.r - 0.5, 0.0, 1.0);
                }
                lit_side = toon_ramp(m, amount);
                // A cast shadow lowers the light amount, so it lands in the
                // material's own shadow tone like the unlit side does.
                tone = mix(tone, vec3(1.0), lit_side);
                color += base.rgb * tone * g.sun_color.rgb;
                if (m.toon_specular.rgb != vec3(0.0)) {
                    vec3 h = normalize(v + g.sun_direction.xyz);
                    float size = m.toon_specular.a;
                    float edge = 1.0 - size * size;
                    float shine = smoothstep(edge - m.toon_specular2.x, edge + m.toon_specular2.x, max(dot(n, h), 0.0));
                    color += m.toon_specular.rgb * g.sun_color.rgb * shine * lit_side;
                }
            } else {
                color += base.rgb * tone;
            }
            for (uint i = 0u; i < count; ++i) {
                Light light = lights[g.bases.z + cluster_indices[g.bases.y + first + i]];
                vec3 to_light = light.position_range.xyz - v_world;
                float distance = length(to_light);
                if (distance >= light.position_range.w) {
                    continue;
                }
                vec3 l = to_light / max(distance, 1.0e-5);
                float strength = distance_falloff(distance, light.position_range.w);
                if (light.color_kind.w > 0.5) {
                    float along = dot(-l, light.direction_cos.xyz);
                    float cone = clamp((along - light.direction_cos.w) * light.cone_shadow.x, 0.0, 1.0);
                    strength *= cone * cone * (3.0 - 2.0 * cone);
                }
                if (strength <= 0.0) {
                    continue;
                }
                float visible = 1.0;
                if ((flags & FLAG_RECEIVE_SHADOWS) != 0u) {
                    visible = local_visibility(light, v_world, geometric, l, distance, gl_FragCoord.xy);
                }
                float amount = clamp((dot(n, l) + wrap) / (1.0 + wrap), 0.0, 1.0) * visible;
                color += base.rgb * light.color_kind.rgb * (strength * toon_ramp(m, amount));
            }
            if (m.toon_edges.w > 0.0) {
                float facing = 1.0 - clamp(dot(n, v), 0.0, 1.0);
                float rim = smoothstep(m.toon_edges.y - m.toon_edges.z, m.toon_edges.y + m.toon_edges.z, facing) * m.toon_edges.w;
                if ((flags & FLAG_RIM_LIT_ONLY) != 0u) {
                    rim *= lit_side;
                }
                color += m.toon_rim.rgb * rim;
            }
        }
        color += emissive;
    }

    if (debug_view != 0u && debug_view != 5u) {
        vec4 mr = texture(metallic_roughness_map, v_uv0);
        if (debug_view == 1u) {
            color = base.rgb;
        } else if (debug_view == 2u) {
            color = n * 0.5 + 0.5;
        } else if (debug_view == 3u) {
            color = vec3(clamp(m.pbr.y * mr.g, 0.0, 1.0));
        } else if (debug_view == 4u) {
            color = vec3(clamp(m.pbr.x * mr.b, 0.0, 1.0));
        } else if (debug_view == 6u) {
            // Lights in this fragment's cluster: blue for none, through green, to red at sixteen or more.
            float load = clamp(float(debug_lights) / 16.0, 0.0, 1.0);
            color = debug_lights == 0u ? vec3(0.02, 0.02, 0.1)
                : mix(mix(vec3(0.0, 0.2, 1.0), vec3(0.0, 1.0, 0.0), clamp(load * 2.0, 0.0, 1.0)),
                      vec3(1.0, 0.0, 0.0), clamp(load * 2.0 - 1.0, 0.0, 1.0));
        } else {
            // Which shadow cascade covers the fragment: red, green, blue, yellow; grey beyond the last.
            const vec3 tints[5] = vec3[5](vec3(1.0, 0.25, 0.25), vec3(0.25, 1.0, 0.25), vec3(0.3, 0.4, 1.0),
                                          vec3(1.0, 1.0, 0.25), vec3(0.5));
            int cascades = int(g.shadow_tint.w + 0.5);
            int index = 4;
            for (int i = 0; i < cascades; ++i) {
                if (view_depth < g.cascade_far[i]) {
                    index = i;
                    break;
                }
            }
            color = tints[index] * clamp(luminance(color), 0.05, 1.0);
        }
        out_color = vec4(finite_color(color), 1.0);
        return;
    }

    bool blended = (flags & FLAG_ALPHA_BLEND) != 0u;
    bool additive = blended && (flags & FLAG_ADDITIVE) != 0u;
    bool premultiplied = blended && (flags & FLAG_PREMULTIPLIED) != 0u;
    if ((flags & FLAG_FOG) != 0u) {
        vec4 fog = fog_between(g, pass.camera_position.xyz, -v, distance_to_camera);
        if (additive) {
            // Added light only fades; fog has nothing to replace.
            color *= 1.0 - fog.a;
        } else if (premultiplied) {
            // The colour already carries its coverage, so the fog that
            // replaces it carries the same coverage.
            color = mix(color, fog.rgb * base.a, fog.a);
        } else {
            color = mix(color, fog.rgb, fog.a);
        }
    }

    float alpha = 1.0;
    if (blended) {
        // The blend state expects colour already multiplied by alpha.
        if (additive) {
            color *= base.a;
            alpha = 0.0;
        } else if (premultiplied) {
            alpha = base.a;
        } else {
            color *= base.a;
            alpha = base.a;
        }
    }
    out_color = vec4(finite_color(color), clamp(alpha, 0.0, 1.0));
}
