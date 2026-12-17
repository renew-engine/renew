//! Blending between two sets of settings: the plain-data half of a
//! volume system. A game keeps a look per place or per state and asks
//! for the mix as the camera moves between them.

use crate::settings::{
    AmbientOcclusion, Bloom, ChromaticAberration, ColorBlind, ColorBlindMode, ColorGrading,
    DepthOfField, Exposure, FilmGrain, Fog, Fxaa, LensDistortion, LightStreaks, MotionBlur,
    Outline, PostSettings, RadialBlur, ScreenFade, ScreenFlash, Sharpen, Tonemap, Vignette,
};

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix_n<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
    std::array::from_fn(|i| mix(a[i], b[i], t))
}

/// For what cannot be interpolated: the first below the midpoint, the
/// second from it.
fn pick<T>(a: T, b: T, t: f32) -> T {
    if t < 0.5 { a } else { b }
}

/// An effect with a switch and a strength, which is what lets it fade in
/// from nothing instead of popping on.
trait Fades: Copy {
    fn on(&self) -> bool;
    /// The same effect, switched on, at `weight` of its strength.
    fn weighted(&self, weight: f32) -> Self;
    /// Every parameter interpolated; both are on.
    fn between(&self, other: &Self, t: f32) -> Self;
}

fn fade<T: Fades>(a: &T, b: &T, t: f32) -> T {
    match (a.on(), b.on()) {
        (true, true) => a.between(b, t),
        (true, false) => a.weighted(1.0 - t),
        (false, true) => b.weighted(t),
        (false, false) => pick(*a, *b, t),
    }
}

impl Fades for Bloom {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            dirt_intensity: self.dirt_intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            threshold: mix(self.threshold, o.threshold, t),
            knee: mix(self.knee, o.knee, t),
            intensity: mix(self.intensity, o.intensity, t),
            scatter: mix(self.scatter, o.scatter, t),
            tint: mix_n(self.tint, o.tint, t),
            clamp: mix(self.clamp, o.clamp, t),
            levels: pick(self.levels, o.levels, t),
            dirt_intensity: mix(self.dirt_intensity, o.dirt_intensity, t),
        }
    }
}

impl Fades for LightStreaks {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            threshold: mix(self.threshold, o.threshold, t),
            intensity: mix(self.intensity, o.intensity, t),
            length: mix(self.length, o.length, t),
            direction: mix_n(self.direction, o.direction, t),
            both_ways: pick(self.both_ways, o.both_ways, t),
            tint: mix_n(self.tint, o.tint, t),
        }
    }
}

impl Fades for Vignette {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            intensity: mix(self.intensity, o.intensity, t),
            smoothness: mix(self.smoothness, o.smoothness, t),
            roundness: mix(self.roundness, o.roundness, t),
            color: mix_n(self.color, o.color, t),
            center: mix_n(self.center, o.center, t),
        }
    }
}

impl Fades for FilmGrain {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            intensity: mix(self.intensity, o.intensity, t),
            size: mix(self.size, o.size, t),
            luminance_response: mix(self.luminance_response, o.luminance_response, t),
        }
    }
}

impl Fades for ChromaticAberration {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            intensity: mix(self.intensity, o.intensity, t),
        }
    }
}

impl Fades for LensDistortion {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            intensity: mix(self.intensity, o.intensity, t),
        }
    }
}

impl Fades for Sharpen {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            strength: self.strength * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            strength: mix(self.strength, o.strength, t),
        }
    }
}

impl Fades for AmbientOcclusion {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            intensity: self.intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            radius: mix(self.radius, o.radius, t),
            intensity: mix(self.intensity, o.intensity, t),
            bias: mix(self.bias, o.bias, t),
            power: mix(self.power, o.power, t),
            samples: pick(self.samples, o.samples, t),
            blur_sharpness: mix(self.blur_sharpness, o.blur_sharpness, t),
            fade_start: mix(self.fade_start, o.fade_start, t),
            fade_end: mix(self.fade_end, o.fade_end, t),
            color: mix_n(self.color, o.color, t),
        }
    }
}

impl Fades for Outline {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            opacity: self.opacity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            color: mix_n(self.color, o.color, t),
            opacity: mix(self.opacity, o.opacity, t),
            thickness: mix(self.thickness, o.thickness, t),
            depth_threshold: mix(self.depth_threshold, o.depth_threshold, t),
            normal_threshold: mix(self.normal_threshold, o.normal_threshold, t),
            softness: mix(self.softness, o.softness, t),
            fade_start: mix(self.fade_start, o.fade_start, t),
            fade_end: mix(self.fade_end, o.fade_end, t),
        }
    }
}

impl Fades for Fog {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            max_opacity: self.max_opacity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            color: mix_n(self.color, o.color, t),
            mode: pick(self.mode, o.mode, t),
            density: mix(self.density, o.density, t),
            start: mix(self.start, o.start, t),
            end: mix(self.end, o.end, t),
            max_opacity: mix(self.max_opacity, o.max_opacity, t),
            height_density: mix(self.height_density, o.height_density, t),
            height_base: mix(self.height_base, o.height_base, t),
            height_falloff: mix(self.height_falloff, o.height_falloff, t),
            sky_amount: mix(self.sky_amount, o.sky_amount, t),
            scatter_amount: mix(self.scatter_amount, o.scatter_amount, t),
            scatter_color: mix_n(self.scatter_color, o.scatter_color, t),
            scatter_direction: mix_n(self.scatter_direction, o.scatter_direction, t),
            scatter_exponent: mix(self.scatter_exponent, o.scatter_exponent, t),
        }
    }
}

impl Fades for RadialBlur {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            strength: self.strength * weight,
            line_intensity: self.line_intensity * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            center: mix_n(self.center, o.center, t),
            strength: mix(self.strength, o.strength, t),
            samples: pick(self.samples, o.samples, t),
            inner_radius: mix(self.inner_radius, o.inner_radius, t),
            line_intensity: mix(self.line_intensity, o.line_intensity, t),
            line_density: mix(self.line_density, o.line_density, t),
            line_color: mix_n(self.line_color, o.line_color, t),
            line_start: mix(self.line_start, o.line_start, t),
            line_rate: mix(self.line_rate, o.line_rate, t),
        }
    }
}

impl Fades for DepthOfField {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            max_blur: self.max_blur * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            mode: pick(self.mode, o.mode, t),
            focus_distance: mix(self.focus_distance, o.focus_distance, t),
            focal_length: mix(self.focal_length, o.focal_length, t),
            aperture: mix(self.aperture, o.aperture, t),
            sensor_height: mix(self.sensor_height, o.sensor_height, t),
            max_blur: mix(self.max_blur, o.max_blur, t),
        }
    }
}

impl Fades for MotionBlur {
    fn on(&self) -> bool {
        self.enabled
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            shutter: self.shutter * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            enabled: true,
            shutter: mix(self.shutter, o.shutter, t),
            samples: pick(self.samples, o.samples, t),
            max_length: mix(self.max_length, o.max_length, t),
        }
    }
}

impl Fades for ColorBlind {
    fn on(&self) -> bool {
        self.mode != ColorBlindMode::Off
    }
    fn weighted(&self, weight: f32) -> Self {
        Self {
            strength: self.strength * weight,
            ..*self
        }
    }
    fn between(&self, o: &Self, t: f32) -> Self {
        Self {
            mode: pick(self.mode, o.mode, t),
            strength: mix(self.strength, o.strength, t),
            simulate: pick(self.simulate, o.simulate, t),
        }
    }
}

/// Grading has no single strength; an ungraded side is the neutral
/// grade, which every parameter can be interpolated toward.
fn grading(a: &ColorGrading, b: &ColorGrading, t: f32) -> ColorGrading {
    let neutral = ColorGrading::default();
    if !a.enabled && !b.enabled {
        return pick(*a, *b, t);
    }
    let from = if a.enabled { a } else { &neutral };
    let to = if b.enabled { b } else { &neutral };
    // The accent hue is a position on a circle; it follows whichever
    // side isolates a colour rather than sweeping through the others.
    let accent_hue = if to.accent_isolation <= 0.0 {
        from.accent_hue
    } else if from.accent_isolation <= 0.0 {
        to.accent_hue
    } else {
        pick(from.accent_hue, to.accent_hue, t)
    };
    ColorGrading {
        enabled: true,
        post_exposure: mix(from.post_exposure, to.post_exposure, t),
        temperature: mix(from.temperature, to.temperature, t),
        tint: mix(from.tint, to.tint, t),
        color_filter: mix_n(from.color_filter, to.color_filter, t),
        contrast: mix(from.contrast, to.contrast, t),
        saturation: mix(from.saturation, to.saturation, t),
        hue_shift: mix(from.hue_shift, to.hue_shift, t),
        lift: mix_n(from.lift, to.lift, t),
        gamma: mix_n(from.gamma, to.gamma, t),
        gain: mix_n(from.gain, to.gain, t),
        split_shadows: mix_n(from.split_shadows, to.split_shadows, t),
        split_highlights: mix_n(from.split_highlights, to.split_highlights, t),
        split_balance: mix(from.split_balance, to.split_balance, t),
        mixer_red: mix_n(from.mixer_red, to.mixer_red, t),
        mixer_green: mix_n(from.mixer_green, to.mixer_green, t),
        mixer_blue: mix_n(from.mixer_blue, to.mixer_blue, t),
        accent_isolation: mix(from.accent_isolation, to.accent_isolation, t),
        accent_hue,
        accent_range: mix(from.accent_range, to.accent_range, t),
    }
}

/// A colour and an amount: the colour of a side with no amount must not
/// tint the other on the way.
fn tinted(a: ([f32; 3], f32), b: ([f32; 3], f32), t: f32) -> ([f32; 3], f32) {
    let color = if a.1 <= 0.0 {
        b.0
    } else if b.1 <= 0.0 {
        a.0
    } else {
        mix_n(a.0, b.0, t)
    };
    (color, mix(a.1, b.1, t))
}

impl PostSettings {
    /// The blend of two looks: `self` at `t = 0`, `other` at `t = 1`.
    ///
    /// Numeric parameters interpolate. An effect that is on in only one
    /// of the two stays on throughout and fades through its own strength
    /// (bloom through its intensity, an outline through its opacity, and
    /// so on), so nothing pops. What cannot be interpolated — the tone
    /// mapping operator, modes, tap counts, the whole stylise effect —
    /// changes at the midpoint.
    #[must_use]
    pub fn blend(&self, other: &Self, t: f32) -> Self {
        if t.is_nan() || t <= 0.0 {
            return self.clone();
        }
        if t >= 1.0 {
            return other.clone();
        }
        let (a, b) = (self, other);
        let (fade_color, fade_amount) = tinted(
            (a.fade.color, a.fade.amount),
            (b.fade.color, b.fade.amount),
            t,
        );
        let (flash_color, flash_amount) = tinted(
            (a.flash.color, a.flash.amount),
            (b.flash.color, b.flash.amount),
            t,
        );
        Self {
            exposure: Exposure {
                mode: pick(a.exposure.mode, b.exposure.mode, t),
                ev: mix(a.exposure.ev, b.exposure.ev, t),
                compensation: mix(a.exposure.compensation, b.exposure.compensation, t),
                min_ev: mix(a.exposure.min_ev, b.exposure.min_ev, t),
                max_ev: mix(a.exposure.max_ev, b.exposure.max_ev, t),
                speed_to_light: mix(a.exposure.speed_to_light, b.exposure.speed_to_light, t),
                speed_to_dark: mix(a.exposure.speed_to_dark, b.exposure.speed_to_dark, t),
                metering: pick(a.exposure.metering, b.exposure.metering, t),
            },
            bloom: fade(&a.bloom, &b.bloom, t),
            streaks: fade(&a.streaks, &b.streaks, t),
            tonemap: Tonemap {
                operator: pick(a.tonemap.operator, b.tonemap.operator, t),
                white_point: mix(a.tonemap.white_point, b.tonemap.white_point, t),
                lut_space: pick(a.tonemap.lut_space, b.tonemap.lut_space, t),
                lut_contribution: mix(a.tonemap.lut_contribution, b.tonemap.lut_contribution, t),
            },
            grading: grading(&a.grading, &b.grading, t),
            vignette: fade(&a.vignette, &b.vignette, t),
            grain: fade(&a.grain, &b.grain, t),
            dither: pick(a.dither, b.dither, t),
            chromatic_aberration: fade(&a.chromatic_aberration, &b.chromatic_aberration, t),
            lens_distortion: fade(&a.lens_distortion, &b.lens_distortion, t),
            fxaa: Fxaa {
                enabled: pick(a.fxaa.enabled, b.fxaa.enabled, t),
                subpixel: mix(a.fxaa.subpixel, b.fxaa.subpixel, t),
                edge_threshold: mix(a.fxaa.edge_threshold, b.fxaa.edge_threshold, t),
                edge_threshold_min: mix(a.fxaa.edge_threshold_min, b.fxaa.edge_threshold_min, t),
            },
            sharpen: fade(&a.sharpen, &b.sharpen, t),
            ambient_occlusion: fade(&a.ambient_occlusion, &b.ambient_occlusion, t),
            outline: fade(&a.outline, &b.outline, t),
            fog: fade(&a.fog, &b.fog, t),
            radial_blur: fade(&a.radial_blur, &b.radial_blur, t),
            stylise: pick(a.stylise, b.stylise, t),
            fade: ScreenFade {
                color: fade_color,
                amount: fade_amount,
            },
            flash: ScreenFlash {
                color: flash_color,
                amount: flash_amount,
            },
            color_blind: fade(&a.color_blind, &b.color_blind, t),
            depth_of_field: fade(&a.depth_of_field, &b.depth_of_field, t),
            motion_blur: fade(&a.motion_blur, &b.motion_blur, t),
            debug_view: pick(a.debug_view, b.debug_view, t),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::TonemapOperator;

    fn dusk() -> PostSettings {
        let mut s = PostSettings::default();
        s.bloom.enabled = true;
        s.bloom.intensity = 0.8;
        s.grading.enabled = true;
        s.grading.saturation = 0.5;
        s.tonemap.operator = TonemapOperator::AgX;
        s.fade.amount = 1.0;
        s.fade.color = [1.0, 0.0, 0.0];
        s
    }

    #[test]
    fn the_ends_of_a_blend_are_its_inputs() {
        let (a, b) = (PostSettings::default(), dusk());
        assert_eq!(a.blend(&b, 0.0), a);
        assert_eq!(a.blend(&b, 1.0), b);
        assert_eq!(a.blend(&b, f32::NAN), a);
        assert_eq!(b.blend(&b, 0.3), b);
    }

    #[test]
    fn an_effect_on_one_side_fades_instead_of_switching() {
        let (a, b) = (PostSettings::default(), dusk());
        let quarter = a.blend(&b, 0.25);
        assert!(quarter.bloom.enabled);
        assert!((quarter.bloom.intensity - 0.2).abs() < 1e-6);
        // Grading moves from neutral, not from whatever the off side held.
        assert!(quarter.grading.enabled);
        assert!((quarter.grading.saturation - 0.875).abs() < 1e-6);
        // The operator cannot be interpolated: it changes at the midpoint.
        assert_eq!(quarter.tonemap.operator, TonemapOperator::Aces);
        assert_eq!(a.blend(&b, 0.5).tonemap.operator, TonemapOperator::AgX);
        // A fade toward red does not pass through the other side's black.
        assert_eq!(quarter.fade.color, [1.0, 0.0, 0.0]);
        assert!((quarter.fade.amount - 0.25).abs() < 1e-6);
        // And back out the other way.
        let leaving = b.blend(&a, 0.75);
        assert!(leaving.bloom.enabled);
        assert!((leaving.bloom.intensity - 0.2).abs() < 1e-6);
    }

    /// An effect: its name, how a look switches it on at a strength,
    /// and how to read back whether it is on and at what strength.
    type Effect = (
        &'static str,
        fn(&mut PostSettings, f32),
        fn(&PostSettings) -> (bool, f32),
    );

    const EFFECTS: [Effect; 15] = [
        (
            "bloom",
            |s, v| {
                s.bloom.enabled = true;
                s.bloom.intensity = v;
            },
            |s| (s.bloom.enabled, s.bloom.intensity),
        ),
        (
            "bloom dirt",
            |s, v| {
                s.bloom.enabled = true;
                s.bloom.dirt_intensity = v;
            },
            |s| (s.bloom.enabled, s.bloom.dirt_intensity),
        ),
        (
            "streaks",
            |s, v| {
                s.streaks.enabled = true;
                s.streaks.intensity = v;
            },
            |s| (s.streaks.enabled, s.streaks.intensity),
        ),
        (
            "vignette",
            |s, v| {
                s.vignette.enabled = true;
                s.vignette.intensity = v;
            },
            |s| (s.vignette.enabled, s.vignette.intensity),
        ),
        (
            "grain",
            |s, v| {
                s.grain.enabled = true;
                s.grain.intensity = v;
            },
            |s| (s.grain.enabled, s.grain.intensity),
        ),
        (
            "chromatic aberration",
            |s, v| {
                s.chromatic_aberration.enabled = true;
                s.chromatic_aberration.intensity = v;
            },
            |s| {
                let c = s.chromatic_aberration;
                (c.enabled, c.intensity)
            },
        ),
        (
            "lens distortion",
            |s, v| {
                s.lens_distortion.enabled = true;
                s.lens_distortion.intensity = v;
            },
            |s| (s.lens_distortion.enabled, s.lens_distortion.intensity),
        ),
        (
            "sharpen",
            |s, v| {
                s.sharpen.enabled = true;
                s.sharpen.strength = v;
            },
            |s| (s.sharpen.enabled, s.sharpen.strength),
        ),
        (
            "ambient occlusion",
            |s, v| {
                s.ambient_occlusion.enabled = true;
                s.ambient_occlusion.intensity = v;
            },
            |s| {
                let ao = s.ambient_occlusion;
                (ao.enabled, ao.intensity)
            },
        ),
        (
            "outline",
            |s, v| {
                s.outline.enabled = true;
                s.outline.opacity = v;
            },
            |s| (s.outline.enabled, s.outline.opacity),
        ),
        (
            "fog",
            |s, v| {
                s.fog.enabled = true;
                s.fog.max_opacity = v;
            },
            |s| (s.fog.enabled, s.fog.max_opacity),
        ),
        (
            "radial blur",
            |s, v| {
                s.radial_blur.enabled = true;
                s.radial_blur.strength = v;
                s.radial_blur.line_intensity = v;
            },
            |s| {
                let r = s.radial_blur;
                // Both strengths fade together, so either reads the same.
                assert!((r.strength - r.line_intensity).abs() < 1e-6, "{r:?}");
                (r.enabled, r.strength)
            },
        ),
        (
            "depth of field",
            |s, v| {
                s.depth_of_field.enabled = true;
                s.depth_of_field.max_blur = v;
            },
            |s| (s.depth_of_field.enabled, s.depth_of_field.max_blur),
        ),
        (
            "motion blur",
            |s, v| {
                s.motion_blur.enabled = true;
                s.motion_blur.shutter = v;
            },
            |s| (s.motion_blur.enabled, s.motion_blur.shutter),
        ),
        (
            "colour vision",
            |s, v| {
                s.color_blind.mode = ColorBlindMode::Deuteranopia;
                s.color_blind.strength = v;
            },
            |s| {
                let c = s.color_blind;
                (c.mode == ColorBlindMode::Deuteranopia, c.strength)
            },
        ),
    ];

    #[test]
    fn every_effect_on_one_side_fades_through_its_own_strength() {
        let off = PostSettings::default();
        for (name, switch_on, read) in EFFECTS {
            let mut on = PostSettings::default();
            switch_on(&mut on, 0.8);
            // Coming in: on from the first step, at a share of its strength.
            let (enabled, strength) = read(&off.blend(&on, 0.25));
            assert!(enabled, "{name}: off a quarter of the way in");
            assert!(
                (strength - 0.2).abs() < 1e-6,
                "{name}: {strength} coming in"
            );
            // Going out: still on, at what is left of its strength.
            let (enabled, strength) = read(&on.blend(&off, 0.25));
            assert!(enabled, "{name}: off a quarter of the way out");
            assert!(
                (strength - 0.6).abs() < 1e-6,
                "{name}: {strength} going out"
            );
        }
    }

    /// A look with every effect on and every number set: `base + k * 0.01`
    /// for the k-th number, so no two numbers are equal and every amount
    /// is above zero.
    fn every_effect_on(base: f32) -> PostSettings {
        let mut s = PostSettings::default();
        for (_, switch_on, _) in EFFECTS {
            switch_on(&mut s, 1.0);
        }
        s.grading.enabled = true;
        s.fxaa.enabled = true;
        s.stylise.enabled = true;
        s.tonemap.lut_space = crate::settings::LutSpace::SceneLog2 {
            min_ev: -10.0,
            max_ev: 6.5,
        };
        s.depth_of_field.mode = crate::settings::FocusMode::TiltShift {
            center: 0.5,
            half_width: 0.1,
        };
        let mut k = 0.0;
        crate::sanitize::visit_numbers(&mut s, &PostSettings::default(), &mut |_, value, _, _| {
            *value = base + k * 0.01;
            k += 1.0;
        });
        s
    }

    /// Every number of `s`, with its name, in the visitor's order.
    fn numbers(s: &PostSettings) -> Vec<(&'static str, f32)> {
        let mut out = Vec::new();
        crate::sanitize::visit_numbers(
            &mut s.clone(),
            &PostSettings::default(),
            &mut |name, value, _, _| out.push((name, *value)),
        );
        out
    }

    #[test]
    fn with_both_sides_on_every_number_interpolates_and_the_rest_switches_at_the_midpoint() {
        let a = every_effect_on(0.1);
        let mut b = every_effect_on(0.5);
        b.color_blind.mode = ColorBlindMode::Protanopia;
        b.color_blind.simulate = !a.color_blind.simulate;
        b.bloom.levels = a.bloom.levels + 1;
        b.streaks.both_ways = !a.streaks.both_ways;
        b.ambient_occlusion.samples = a.ambient_occlusion.samples + 4;
        b.radial_blur.samples = a.radial_blur.samples + 4;
        b.motion_blur.samples = a.motion_blur.samples + 4;

        // Whole settings that cannot be interpolated, and the accent hue
        // (a position on a circle; both sides isolate a colour here).
        let picked = |name: &str| {
            name.starts_with("stylise.")
                || name.starts_with("tonemap.lut_space.")
                || name.starts_with("depth_of_field.mode.")
                || name == "grading.accent_hue"
        };
        let (from, to) = (numbers(&a), numbers(&b));
        for t in [0.25, 0.75] {
            let mixed = a.blend(&b, t);
            for (((name, got), (_, x)), (_, y)) in numbers(&mixed).into_iter().zip(&from).zip(&to) {
                let want = if picked(name) {
                    if t < 0.5 { *x } else { *y }
                } else {
                    x + (y - x) * t
                };
                assert!(
                    (got - want).abs() < 1e-5,
                    "{name} at {t}: {got}, want {want}"
                );
            }
            let side = if t < 0.5 { &a } else { &b };
            assert_eq!(mixed.color_blind.mode, side.color_blind.mode, "at {t}");
            assert_eq!(mixed.color_blind.simulate, side.color_blind.simulate);
            assert_eq!(mixed.bloom.levels, side.bloom.levels, "at {t}");
            assert_eq!(mixed.streaks.both_ways, side.streaks.both_ways, "at {t}");
            assert_eq!(
                mixed.ambient_occlusion.samples,
                side.ambient_occlusion.samples
            );
            assert_eq!(
                mixed.radial_blur.samples, side.radial_blur.samples,
                "at {t}"
            );
            assert_eq!(
                mixed.motion_blur.samples, side.motion_blur.samples,
                "at {t}"
            );
            assert_eq!(mixed.stylise, side.stylise, "at {t}");
            assert!(mixed.grading.enabled && mixed.bloom.enabled && mixed.fog.enabled);
        }
    }

    #[test]
    fn two_ungraded_looks_switch_their_grading_at_the_midpoint() {
        // Neither side grades, so nothing is interpolated toward neutral:
        // the stored numbers stay those of whichever side is nearer.
        let mut a = PostSettings::default();
        a.grading.saturation = 0.2;
        let mut b = PostSettings::default();
        b.grading.saturation = 0.9;
        assert_eq!(a.blend(&b, 0.25).grading, a.grading);
        assert_eq!(a.blend(&b, 0.75).grading, b.grading);
        assert!(!a.blend(&b, 0.5).grading.enabled);
    }

    #[test]
    fn the_accent_hue_follows_the_side_that_isolates_a_colour() {
        let mut plain = PostSettings::default();
        plain.grading.enabled = true;
        plain.grading.accent_hue = 0.1;
        let mut accent = plain.clone();
        accent.grading.accent_isolation = 1.0;
        accent.grading.accent_hue = 0.9;
        // Into an accent and out of one: the hue is the accent's all the
        // way, never a sweep through the hues between.
        for t in [0.1, 0.5, 0.9] {
            assert_eq!(plain.blend(&accent, t).grading.accent_hue, 0.9, "in at {t}");
            assert_eq!(
                accent.blend(&plain, t).grading.accent_hue,
                0.9,
                "out at {t}"
            );
        }
        // Two accents: the hue switches at the midpoint.
        let mut other = accent.clone();
        other.grading.accent_hue = 0.4;
        assert_eq!(accent.blend(&other, 0.25).grading.accent_hue, 0.9);
        assert_eq!(accent.blend(&other, 0.75).grading.accent_hue, 0.4);
    }

    #[test]
    fn a_fade_present_on_both_sides_blends_its_colour() {
        let mut red = PostSettings::default();
        red.fade.amount = 0.5;
        red.fade.color = [1.0, 0.0, 0.0];
        let mut blue = red.clone();
        blue.fade.color = [0.0, 0.0, 1.0];
        blue.fade.amount = 1.0;
        let half = red.blend(&blue, 0.5);
        assert_eq!(half.fade.color, [0.5, 0.0, 0.5]);
        assert!((half.fade.amount - 0.75).abs() < 1e-6);
        // A flash that only one side has keeps that side's colour.
        let mut flash = PostSettings::default();
        flash.flash.amount = 2.0;
        flash.flash.color = [0.0, 1.0, 0.0];
        let quarter = flash.blend(&PostSettings::default(), 0.25);
        assert_eq!(quarter.flash.color, [0.0, 1.0, 0.0]);
        assert!((quarter.flash.amount - 1.5).abs() < 1e-6);
    }
}
