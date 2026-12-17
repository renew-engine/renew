// The end of the chain, shared by every pass that can be its last: film
// grain, colour-vision filter, flash, fade, dithering, and the transform
// to the target. Colours arrive display encoded (sRGB transfer), which is
// the space every pass after tone mapping works in.

// Film grain on the finished picture, after anti-aliasing and sharpening
// so neither softens nor amplifies it. Each cell of `size` output pixels
// gets its own value, new every frame.
vec3 film_grain(vec3 encoded, vec2 pixel) {
    if (g.grain.w <= 0.5) {
        return encoded;
    }
    vec2 cell = floor(pixel / max(g.grain.y, 1.0));
    float noise = hash12(cell + vec2(g.frame.y * 17.0, g.frame.y * 59.0)) * 2.0 - 1.0;
    float level = 1.0 - sqrt(clamp(luminance(encoded), 0.0, 1.0));
    return encoded + encoded * noise * g.grain.x * mix(1.0, level, g.grain.z);
}

// Dichromat simulation in linear light: the missing cone's response is
// rebuilt from the two that remain.
vec3 dichromat(vec3 lin, int mode) {
    if (mode == 1) {
        return vec3(
            dot(lin, vec3(0.152286, 1.052583, -0.204868)),
            dot(lin, vec3(0.114503, 0.786281, 0.099216)),
            dot(lin, vec3(-0.003882, -0.048116, 1.051998)));
    }
    if (mode == 2) {
        return vec3(
            dot(lin, vec3(0.367322, 0.860646, -0.227968)),
            dot(lin, vec3(0.280085, 0.672501, 0.047413)),
            dot(lin, vec3(-0.011820, 0.042940, 0.968881)));
    }
    return vec3(
        dot(lin, vec3(1.255528, -0.076749, -0.178779)),
        dot(lin, vec3(-0.078411, 0.930809, 0.147602)),
        dot(lin, vec3(0.004733, 0.691367, 0.303900)));
}

// What a dichromat cannot tell apart is moved onto the channels they can
// see: the simulated loss is redistributed rather than discarded.
vec3 color_vision(vec3 lin) {
    int mode = int(g.color_blind.x + 0.5);
    vec3 seen = dichromat(lin, mode);
    if (g.color_blind.z > 0.5) {
        return mix(lin, seen, g.color_blind.y);
    }
    vec3 lost = lin - seen;
    vec3 shifted;
    if (mode == 3) {
        // Tritan: the blue-yellow difference moves onto red and green.
        shifted = vec3(lost.r + 0.7 * lost.b, lost.g + 0.7 * lost.b, 0.0);
    } else {
        // Protan and deutan: the red-green difference moves onto
        // green (as lightness) and blue.
        shifted = vec3(0.0, lost.g + 0.7 * lost.r, lost.b + 0.7 * lost.r);
    }
    return max(lin + shifted * g.color_blind.y, 0.0);
}

// Two independent uniform samples make a triangular distribution: the
// dither's error has constant variance whatever the value, so no band
// survives and no brightness is added. The samples must be independent,
// which is why this is a hash and not the gradient noise used elsewhere
// (whose values at two offsets differ by a constant). The amplitude is one
// step of the target (`g.target.z`), and it shrinks to nothing within a
// step of black and of white: there is no band to hide past the ends, and
// noise there would only speckle a black screen or a white one.
vec3 dithered(vec3 encoded, vec2 pixel) {
    float step_size = g.target.z;
    vec3 offset = (hash32(pixel) - hash32(pixel + vec2(113.7, 59.3))) * step_size;
    vec3 room = clamp(min(encoded, 1.0 - encoded) / max(step_size, 1e-6), 0.0, 1.0);
    return clamp(encoded + offset * room, 0.0, 1.0);
}

// Everything after the grain, for a pass that has already grained its
// input (stylise grains before it quantises).
vec3 finish_grained(vec3 encoded, vec2 pixel) {
    if (g.color_blind.x > 0.5 || g.flash.a > 0.0) {
        vec3 lin = srgb_decode(encoded);
        if (g.color_blind.x > 0.5) {
            lin = color_vision(lin);
        }
        lin += g.flash.rgb * g.flash.a;
        encoded = srgb_encode(lin);
    }
    encoded = mix(clamp(encoded, 0.0, 1.0), g.fade.rgb, g.fade.a);
    if (g.target.y > 0.5) {
        encoded = dithered(encoded, pixel);
    }
    return g.target.x > 0.5 ? srgb_decode(encoded) : encoded;
}

vec3 finish(vec3 encoded, vec2 pixel) {
    return finish_grained(film_grain(encoded, pixel), pixel);
}

// What a display-referred pass writes: the finished pixel when it is the
// last pass, otherwise the encoded colour with its luma in alpha for the
// passes that follow. The intermediate is half float, so nothing is
// quantised before the last pass dithers.
vec4 chain_output(vec3 encoded, bool last, vec2 pixel) {
    if (last) {
        return vec4(finish(encoded, pixel), 1.0);
    }
    encoded = clamp(encoded, 0.0, 1.0);
    return vec4(encoded, dot(encoded, vec3(0.299, 0.587, 0.114)));
}
