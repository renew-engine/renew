//! The frame boundary: every number a caller hands over is made safe
//! before anything is computed from it.
//!
//! A frame description is caller data — gameplay, animation, files. One
//! value that is not a number must not stop the frame or reach a pixel, so
//! each kind of input has one rule here, applied the same way every frame:
//!
//! - a **light**, **draw**, **view**, **billboard** or **debug line** whose
//!   placement is not finite is left out and counted;
//! - a **parameter** that is not finite or is out of its range is replaced
//!   by the nearest sensible value (its range's edge, or its default) and
//!   counted in [`FrameStats::values_sanitized`](crate::FrameStats).

use renew_math::{Aabb3, Mat4, Vec3};

use crate::frame::{
    Ambient, DirectionalLight, Environment, Fog, FogMode, HeightFog, Light, LocalShadows,
    PointLight, Sky, SpotLight, SunDisc, SunShadows,
};

/// The largest magnitude a colour channel or strength may have; beyond it
/// half-float targets overflow to infinity.
pub(crate) const MAX_RADIANCE: f32 = 6.0e4;
/// The largest distance, range or size accepted, metres.
pub(crate) const MAX_DISTANCE: f32 = 1.0e7;

/// Counts the values that were replaced.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Repairs(pub u32);

impl Repairs {
    /// `value` when it is finite and inside `low..=high`; otherwise the
    /// nearest bound (or `fallback` when it is not a number), counted.
    pub(crate) fn range(&mut self, value: f32, low: f32, high: f32, fallback: f32) -> f32 {
        if value.is_nan() {
            self.0 += 1;
            fallback
        } else if value < low {
            self.0 += 1;
            low
        } else if value > high {
            self.0 += 1;
            high
        } else {
            value
        }
    }

    /// A linear colour: each channel finite and in `0..=MAX_RADIANCE`.
    pub(crate) fn color(&mut self, color: [f32; 3]) -> [f32; 3] {
        color.map(|channel| self.range(channel, 0.0, MAX_RADIANCE, 0.0))
    }

    /// A linear colour with straight alpha in `0..=1`.
    pub(crate) fn color_alpha(&mut self, color: [f32; 4]) -> [f32; 4] {
        [
            self.range(color[0], 0.0, MAX_RADIANCE, 0.0),
            self.range(color[1], 0.0, MAX_RADIANCE, 0.0),
            self.range(color[2], 0.0, MAX_RADIANCE, 0.0),
            self.range(color[3], 0.0, 1.0, 1.0),
        ]
    }
}

/// Whether every component is a finite number.
pub(crate) fn finite_vec(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// Whether every element is a finite number.
pub(crate) fn finite_mat(m: &Mat4) -> bool {
    m.cols
        .iter()
        .all(|c| c.x.is_finite() && c.y.is_finite() && c.z.is_finite() && c.w.is_finite())
}

/// Whether both corners are finite and ordered.
pub(crate) fn finite_aabb(bounds: &Aabb3) -> bool {
    let (low, high) = (bounds.min(), bounds.max());
    finite_vec(low) && finite_vec(high) && low.x <= high.x && low.y <= high.y && low.z <= high.z
}

/// A unit vector along `v`, or `None` when it has no finite direction.
pub(crate) fn direction(v: Vec3) -> Option<Vec3> {
    if finite_vec(v) {
        v.try_normalize()
    } else {
        None
    }
}

/// The determinant of the upper-left 3×3 of `m`: negative when the
/// transform mirrors.
pub(crate) fn linear_determinant(m: &Mat4) -> f32 {
    let [a, b, c, _] = m.cols;
    a.x * (b.y * c.z - b.z * c.y) - b.x * (a.y * c.z - a.z * c.y) + c.x * (a.y * b.z - a.z * b.y)
}

fn local_shadows(shadows: Option<LocalShadows>, repairs: &mut Repairs) -> Option<LocalShadows> {
    shadows.map(|shadows| LocalShadows {
        constant_bias: repairs.range(shadows.constant_bias, 0.0, 64.0, 1.5),
        normal_bias: repairs.range(shadows.normal_bias, 0.0, 64.0, 1.5),
        softness: repairs.range(shadows.softness, 0.0, 16.0, 1.0),
        strength: repairs.range(shadows.strength, 0.0, 1.0, 1.0),
    })
}

/// Whether a light reaches nowhere: its range is a finite number no
/// greater than zero (a light faded out through its range). Such a light
/// is left out without being counted as invalid.
pub(crate) fn lights_nothing(light: &Light) -> bool {
    let range = match *light {
        Light::Point(point) => point.range,
        Light::Spot(spot) => spot.range,
    };
    range.is_finite() && range <= 0.0
}

/// A light made safe, or `None` when it cannot be placed (a position,
/// direction or range that is not finite, or a range that is not positive).
pub(crate) fn light(light: &Light, repairs: &mut Repairs) -> Option<Light> {
    match *light {
        Light::Point(point) => {
            if !finite_vec(point.position) || !point.range.is_finite() || point.range <= 0.0 {
                return None;
            }
            Some(Light::Point(PointLight {
                position: point.position,
                color: repairs.color(point.color),
                intensity: repairs.range(point.intensity, 0.0, MAX_RADIANCE, 0.0),
                range: point.range.min(MAX_DISTANCE),
                shadows: local_shadows(point.shadows, repairs),
                layers: point.layers,
            }))
        }
        Light::Spot(spot) => {
            if !finite_vec(spot.position) || !spot.range.is_finite() || spot.range <= 0.0 {
                return None;
            }
            let aim = direction(spot.direction)?;
            // Half angles: the outer one inside (0, 89°], the inner one inside [0, outer].
            let outer = repairs.range(spot.outer_angle, 0.01, 1.55, 0.6);
            let inner = repairs.range(spot.inner_angle, 0.0, outer, outer * 0.75);
            Some(Light::Spot(SpotLight {
                position: spot.position,
                direction: aim,
                color: repairs.color(spot.color),
                intensity: repairs.range(spot.intensity, 0.0, MAX_RADIANCE, 0.0),
                range: spot.range.min(MAX_DISTANCE),
                inner_angle: inner,
                outer_angle: outer,
                shadows: local_shadows(spot.shadows, repairs),
                layers: spot.layers,
            }))
        }
    }
}

/// The sun made safe, or `None` when its direction is not a direction.
pub(crate) fn sun(sun: &DirectionalLight, repairs: &mut Repairs) -> Option<DirectionalLight> {
    let Some(travel) = direction(sun.direction) else {
        repairs.0 += 1;
        return None;
    };
    let defaults = SunShadows::default();
    Some(DirectionalLight {
        direction: travel,
        color: repairs.color(sun.color),
        illuminance: repairs.range(sun.illuminance, 0.0, MAX_RADIANCE, 0.0),
        shadows: sun.shadows.map(|shadows| SunShadows {
            cascades: shadows.cascades.clamp(1, 4),
            distance: repairs.range(shadows.distance, 0.01, 1.0e5, defaults.distance),
            split_lambda: repairs.range(shadows.split_lambda, 0.0, 1.0, defaults.split_lambda),
            constant_bias: repairs.range(shadows.constant_bias, 0.0, 64.0, defaults.constant_bias),
            slope_bias: repairs.range(shadows.slope_bias, 0.0, 64.0, defaults.slope_bias),
            normal_bias: repairs.range(shadows.normal_bias, 0.0, 64.0, defaults.normal_bias),
            softness: repairs.range(shadows.softness, 0.0, 16.0, defaults.softness),
            strength: repairs.range(shadows.strength, 0.0, 1.0, defaults.strength),
            tint: repairs.color(shadows.tint),
            fade: repairs.range(shadows.fade, 0.0, 1.0, defaults.fade),
            caster_extrusion: repairs.range(
                shadows.caster_extrusion,
                0.0,
                1.0e5,
                defaults.caster_extrusion,
            ),
        }),
    })
}

/// Ambient light, sky and fog made safe.
pub(crate) fn environment(environment: &Environment, repairs: &mut Repairs) -> Environment {
    let ambient = match environment.ambient {
        Ambient::Constant(color) => Ambient::Constant(repairs.color(color)),
        Ambient::Hemisphere { sky, ground } => Ambient::Hemisphere {
            sky: repairs.color(sky),
            ground: repairs.color(ground),
        },
        Ambient::Trilight {
            sky,
            equator,
            ground,
        } => Ambient::Trilight {
            sky: repairs.color(sky),
            equator: repairs.color(equator),
            ground: repairs.color(ground),
        },
        // Harmonic coefficients are signed.
        Ambient::SphericalHarmonics(coefficients) => Ambient::SphericalHarmonics(
            coefficients
                .map(|rgb| rgb.map(|value| repairs.range(value, -MAX_RADIANCE, MAX_RADIANCE, 0.0))),
        ),
    };
    let sky = match environment.sky {
        Sky::Color(color) => Sky::Color(repairs.color(color)),
        Sky::Gradient {
            zenith,
            horizon,
            ground,
            horizon_sharpness,
            sun_disc,
        } => Sky::Gradient {
            zenith: repairs.color(zenith),
            horizon: repairs.color(horizon),
            ground: repairs.color(ground),
            horizon_sharpness: repairs.range(horizon_sharpness, 0.01, 64.0, 2.5),
            sun_disc: sun_disc.map(|disc| SunDisc {
                angular_radius: repairs.range(disc.angular_radius, 0.0, 1.5, 0.02),
                intensity: repairs.range(disc.intensity, 0.0, MAX_RADIANCE, 0.0),
                glow: repairs.range(disc.glow, 0.0, MAX_RADIANCE, 0.0),
            }),
        },
        Sky::Cube {
            texture,
            intensity,
            rotation_y,
        } => Sky::Cube {
            texture,
            intensity: repairs.range(intensity, 0.0, MAX_RADIANCE, 1.0),
            rotation_y: repairs.range(rotation_y, -1.0e4, 1.0e4, 0.0),
        },
        Sky::Equirect {
            texture,
            intensity,
            rotation_y,
        } => Sky::Equirect {
            texture,
            intensity: repairs.range(intensity, 0.0, MAX_RADIANCE, 1.0),
            rotation_y: repairs.range(rotation_y, -1.0e4, 1.0e4, 0.0),
        },
    };
    let fog = environment.fog;
    let start = repairs.range(fog.start, 0.0, MAX_DISTANCE, 0.0);
    let fog = Fog {
        mode: fog.mode,
        color: repairs.color(fog.color),
        start,
        // Linear fog needs an end beyond its start, by a margin that
        // survives rounding at any distance.
        end: if fog.mode == FogMode::Linear {
            let least = start * 1.001 + 1.0e-3;
            repairs.range(fog.end, least, MAX_DISTANCE * 2.0, least + 1.0)
        } else {
            repairs.range(fog.end, 0.0, MAX_DISTANCE * 2.0, 0.0)
        },
        density: repairs.range(fog.density, 0.0, 1.0e3, 0.0),
        max_opacity: repairs.range(fog.max_opacity, 0.0, 1.0, 1.0),
        height: fog.height.map(|height| HeightFog {
            base: repairs.range(height.base, -MAX_DISTANCE, MAX_DISTANCE, 0.0),
            falloff: repairs.range(height.falloff, 1.0e-4, 1.0e3, 0.1),
            density: repairs.range(height.density, 0.0, 1.0e3, 0.0),
        }),
        affect_sky: fog.affect_sky,
        sun_scatter: repairs.range(fog.sun_scatter, 0.0, 1.0, 0.0),
    };
    Environment {
        ambient,
        ambient_intensity: repairs.range(environment.ambient_intensity, 0.0, MAX_RADIANCE, 1.0),
        sky,
        fog,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: [f32; 10] = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -0.0,
        -1.0,
        1.0e30,
        -1.0e30,
        f32::MAX,
        f32::MIN_POSITIVE,
    ];

    fn pick(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        HOSTILE[(*seed >> 24) as usize % HOSTILE.len()]
    }

    #[test]
    fn ranges_replace_what_is_not_a_number_and_clamp_the_rest() {
        let mut repairs = Repairs::default();
        assert_eq!(repairs.range(0.5, 0.0, 1.0, 0.25), 0.5);
        assert_eq!(repairs.0, 0);
        assert_eq!(repairs.range(f32::NAN, 0.0, 1.0, 0.25), 0.25);
        assert_eq!(repairs.range(f32::INFINITY, 0.0, 1.0, 0.25), 1.0);
        assert_eq!(repairs.range(-3.0, 0.0, 1.0, 0.25), 0.0);
        assert_eq!(repairs.0, 3);
        assert_eq!(repairs.color([f32::NAN, -1.0, 2.0]), [0.0, 0.0, 2.0]);
    }

    #[test]
    fn hostile_lights_are_refused_or_made_finite() {
        let mut seed = 7;
        for _ in 0..2000 {
            let mut repairs = Repairs::default();
            let spot = Light::Spot(SpotLight {
                position: Vec3::new(pick(&mut seed), pick(&mut seed), pick(&mut seed)),
                direction: Vec3::new(pick(&mut seed), pick(&mut seed), pick(&mut seed)),
                color: [pick(&mut seed), pick(&mut seed), pick(&mut seed)],
                intensity: pick(&mut seed),
                range: pick(&mut seed),
                inner_angle: pick(&mut seed),
                outer_angle: pick(&mut seed),
                shadows: Some(LocalShadows {
                    constant_bias: pick(&mut seed),
                    normal_bias: pick(&mut seed),
                    softness: pick(&mut seed),
                    strength: pick(&mut seed),
                }),
                layers: u32::MAX,
            });
            if let Some(Light::Spot(safe)) = light(&spot, &mut repairs) {
                assert!(finite_vec(safe.position) && finite_vec(safe.direction));
                assert!((safe.direction.length() - 1.0).abs() < 1.0e-3);
                assert!(safe.range > 0.0 && safe.range <= MAX_DISTANCE);
                assert!(safe.outer_angle >= 0.01 && safe.outer_angle <= 1.55);
                assert!(safe.inner_angle >= 0.0 && safe.inner_angle <= safe.outer_angle);
                assert!(
                    safe.intensity.is_finite()
                        && safe.color.iter().all(|c| c.is_finite() && *c >= 0.0)
                );
                let shadows = safe.shadows.unwrap();
                assert!(
                    shadows.strength >= 0.0
                        && shadows.strength <= 1.0
                        && shadows.softness.is_finite()
                );
            }
        }
    }

    #[test]
    fn a_hostile_sun_and_environment_come_out_finite() {
        let mut seed = 99;
        for _ in 0..500 {
            let mut repairs = Repairs::default();
            let hostile_sun = DirectionalLight {
                direction: Vec3::new(pick(&mut seed), pick(&mut seed), pick(&mut seed)),
                color: [pick(&mut seed), pick(&mut seed), pick(&mut seed)],
                illuminance: pick(&mut seed),
                shadows: Some(SunShadows {
                    cascades: u32::MAX,
                    distance: pick(&mut seed),
                    split_lambda: pick(&mut seed),
                    constant_bias: pick(&mut seed),
                    slope_bias: pick(&mut seed),
                    normal_bias: pick(&mut seed),
                    softness: pick(&mut seed),
                    strength: pick(&mut seed),
                    tint: [pick(&mut seed), pick(&mut seed), pick(&mut seed)],
                    fade: pick(&mut seed),
                    caster_extrusion: pick(&mut seed),
                }),
            };
            if let Some(safe) = sun(&hostile_sun, &mut repairs) {
                let shadows = safe.shadows.unwrap();
                assert!(finite_vec(safe.direction) && safe.illuminance.is_finite());
                assert!((1..=4).contains(&shadows.cascades));
                assert!(shadows.distance > 0.0 && shadows.distance.is_finite());
                assert!(
                    (0.0..=1.0).contains(&shadows.split_lambda)
                        && (0.0..=1.0).contains(&shadows.fade)
                );
            }
            let hostile = Environment {
                ambient: Ambient::SphericalHarmonics([[pick(&mut seed); 3]; 9]),
                ambient_intensity: pick(&mut seed),
                sky: Sky::Gradient {
                    zenith: [pick(&mut seed); 3],
                    horizon: [pick(&mut seed); 3],
                    ground: [pick(&mut seed); 3],
                    horizon_sharpness: pick(&mut seed),
                    sun_disc: Some(SunDisc {
                        angular_radius: pick(&mut seed),
                        intensity: pick(&mut seed),
                        glow: pick(&mut seed),
                    }),
                },
                fog: Fog {
                    mode: FogMode::Linear,
                    color: [pick(&mut seed); 3],
                    start: pick(&mut seed),
                    end: pick(&mut seed),
                    density: pick(&mut seed),
                    max_opacity: pick(&mut seed),
                    height: Some(HeightFog {
                        base: pick(&mut seed),
                        falloff: pick(&mut seed),
                        density: pick(&mut seed),
                    }),
                    affect_sky: true,
                    sun_scatter: pick(&mut seed),
                },
            };
            let safe = environment(&hostile, &mut repairs);
            assert!(safe.ambient_intensity.is_finite() && safe.ambient_intensity >= 0.0);
            assert!(safe.fog.end > safe.fog.start && safe.fog.end.is_finite());
            let height = safe.fog.height.unwrap();
            assert!(height.falloff > 0.0 && height.density.is_finite() && height.base.is_finite());
            assert!((0.0..=1.0).contains(&safe.fog.max_opacity));
        }
    }

    #[test]
    fn only_finite_ordered_boxes_are_bounds() {
        let unit = Vec3::new(1.0, 1.0, 1.0);
        assert!(finite_aabb(&Aabb3::new(-unit, unit)));
        assert!(finite_aabb(&Aabb3::new(unit, unit)), "a point is a box");
        for (min, max) in [
            (Vec3::new(f32::NAN, 0.0, 0.0), unit),
            (-unit, Vec3::new(1.0, f32::INFINITY, 1.0)),
            (Vec3::new(0.0, 0.0, f32::NEG_INFINITY), unit),
            // Inside out on one axis.
            (Vec3::new(-1.0, 2.0, -1.0), unit),
        ] {
            assert!(!finite_aabb(&Aabb3 { min, max }), "{min:?} .. {max:?}");
        }
    }

    #[test]
    fn image_skies_keep_their_texture_and_take_a_safe_strength_and_turn() {
        const TEXTURE: crate::handle::TextureHandle =
            crate::handle::TextureHandle::from_parts(4, 2);
        let makers: [fn(f32, f32) -> Sky; 2] = [
            |intensity, rotation_y| Sky::Cube {
                texture: TEXTURE,
                intensity,
                rotation_y,
            },
            |intensity, rotation_y| Sky::Equirect {
                texture: TEXTURE,
                intensity,
                rotation_y,
            },
        ];
        for make in makers {
            for (given, kept, repaired) in [
                (make(f32::NAN, f32::NAN), make(1.0, 0.0), 2),
                (make(-3.0, 2.0e4), make(0.0, 1.0e4), 2),
                (make(2.0, 0.5), make(2.0, 0.5), 0),
            ] {
                let mut repairs = Repairs::default();
                let safe = environment(
                    &Environment {
                        sky: given,
                        ..Environment::default()
                    },
                    &mut repairs,
                );
                assert_eq!(safe.sky, kept, "{given:?}");
                assert_eq!(repairs.0, repaired, "{given:?}");
            }
        }
    }

    #[test]
    fn mirrors_have_a_negative_determinant() {
        assert!(linear_determinant(&Mat4::IDENTITY) > 0.0);
        assert!(linear_determinant(&Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0))) < 0.0);
        assert!(linear_determinant(&Mat4::from_scale(Vec3::new(-1.0, -2.0, 1.0))) > 0.0);
    }
}
