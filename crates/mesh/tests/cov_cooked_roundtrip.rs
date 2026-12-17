//! The cooked model: a scene that fills every table round-trips, and
//! every way the bytes can be wrong gets its own named refusal.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use renew_mesh::cooked::{self, CookedError, HEADER_LEN};
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{
    Camera, Clip, Filter, Interpolation, Light, LightKind, Material, MipFilter, Node, Projection,
    Property, Sampler, Scene, SceneError, Track, Wrap,
};

#[path = "shared/cov_rich_scene.rs"]
mod rich;

/// Rewrites a cooked file's payload, then fixes its length and checksum
/// so the edit is the only thing wrong with it.
fn repack(bytes: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut payload = bytes[HEADER_LEN..].to_vec();
    edit(&mut payload);
    let mut out = bytes[..HEADER_LEN].to_vec();
    out[12..20].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    out[20..24].copy_from_slice(&cooked::crc32(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Where the payloads of two cooked scenes first differ.
fn first_difference(a: &Scene, b: &Scene) -> usize {
    let (a, b) = (cooked::write(a), cooked::write(b));
    a[HEADER_LEN..]
        .iter()
        .zip(&b[HEADER_LEN..])
        .position(|(x, y)| x != y)
        .expect("the two scenes cook differently")
}

fn with_light(kind: LightKind) -> Scene {
    Scene {
        lights: vec![Light {
            kind,
            ..Light::default()
        }],
        ..Scene::default()
    }
}

fn with_camera(projection: Projection) -> Scene {
    Scene {
        cameras: vec![Camera {
            name: None,
            projection,
        }],
        ..Scene::default()
    }
}

fn with_material(material: Material) -> Scene {
    Scene {
        materials: vec![material],
        ..Scene::default()
    }
}

fn with_sampler(sampler: Sampler) -> Scene {
    Scene {
        samplers: vec![sampler],
        ..Scene::default()
    }
}

fn with_track(property: Property, interpolation: Interpolation) -> Scene {
    Scene {
        clips: vec![Clip {
            name: None,
            duration: 0.0,
            tracks: vec![Track {
                node: 0,
                property,
                interpolation,
                width: 3,
                times: Vec::new(),
                values: Vec::new(),
            }],
        }],
        ..Scene::default()
    }
}

/// Patches the byte at `at` of the payload, and reads the result.
fn read_patched(scene: &Scene, at: usize, value: u8) -> Result<Scene, CookedError> {
    let bytes = cooked::write(scene);
    cooked::read(&repack(&bytes, |payload| payload[at] = value))
}

#[test]
fn a_scene_that_fills_every_table_comes_back_equal() {
    let scene = rich::rich_scene();
    scene.validate().expect("the fixture is a valid scene");
    let bytes = cooked::write(&scene);
    assert!(cooked::looks_like(&bytes));
    assert_eq!(cooked::read(&bytes), Ok(scene.clone()));
    assert_eq!(cooked::write(&scene), bytes, "cooking is deterministic");
}

#[test]
fn an_alpha_mode_is_stored_and_a_made_up_one_is_refused() {
    let mask = Material {
        alpha: Alpha::Mask { cutoff: 0.25 },
        ..Material::default()
    };
    let blend = Material {
        alpha: Alpha::Blend,
        ..Material::default()
    };
    for material in [mask, blend] {
        let scene = with_material(material);
        assert_eq!(cooked::read(&cooked::write(&scene)), Ok(scene));
    }
    let at = first_difference(
        &with_material(Material::default()),
        &with_material(blend_of_default()),
    );
    assert_eq!(
        read_patched(&with_material(Material::default()), at, 7),
        Err(CookedError::Malformed {
            what: "an alpha mode"
        })
    );
}

fn blend_of_default() -> Material {
    Material {
        alpha: Alpha::Blend,
        ..Material::default()
    }
}

#[test]
fn a_projection_and_a_light_kind_outside_their_codes_are_refused() {
    let perspective = Projection::Perspective {
        yfov: 1.0,
        aspect: None,
        znear: 0.1,
        zfar: None,
    };
    let orthographic = Projection::Orthographic {
        xmag: 1.0,
        ymag: 1.0,
        znear: 0.1,
        zfar: 2.0,
    };
    let at = first_difference(&with_camera(perspective), &with_camera(orthographic));
    assert_eq!(
        read_patched(&with_camera(perspective), at, 9),
        Err(CookedError::Malformed {
            what: "a projection"
        })
    );
    assert_eq!(
        cooked::read(&cooked::write(&with_camera(orthographic))),
        Ok(with_camera(orthographic))
    );

    let at = first_difference(
        &with_light(LightKind::Directional),
        &with_light(LightKind::Point),
    );
    assert_eq!(
        read_patched(&with_light(LightKind::Point), at, 9),
        Err(CookedError::Malformed {
            what: "a light kind"
        })
    );
}

#[test]
fn a_sampler_code_outside_its_range_is_refused_by_name() {
    let base = Sampler {
        mag: Filter::Nearest,
        min: Filter::Nearest,
        mip: MipFilter::None,
        wrap_u: Wrap::Repeat,
        wrap_v: Wrap::Repeat,
    };
    let cases = [
        (
            Sampler {
                mag: Filter::Linear,
                ..base
            },
            "a filter",
        ),
        (
            Sampler {
                min: Filter::Linear,
                ..base
            },
            "a filter",
        ),
        (
            Sampler {
                mip: MipFilter::Nearest,
                ..base
            },
            "a mip filter",
        ),
        (
            Sampler {
                wrap_u: Wrap::ClampToEdge,
                ..base
            },
            "a wrap mode",
        ),
        (
            Sampler {
                wrap_v: Wrap::MirroredRepeat,
                ..base
            },
            "a wrap mode",
        ),
    ];
    for (changed, what) in cases {
        let at = first_difference(&with_sampler(base), &with_sampler(changed));
        assert_eq!(
            read_patched(&with_sampler(base), at, 9),
            Err(CookedError::Malformed { what })
        );
    }
}

#[test]
fn a_track_code_outside_its_range_is_refused_by_name() {
    let base = with_track(Property::Translation, Interpolation::Step);
    let at = first_difference(&base, &with_track(Property::Rotation, Interpolation::Step));
    assert_eq!(
        read_patched(&base, at, 9),
        Err(CookedError::Malformed {
            what: "a track property"
        })
    );
    let at = first_difference(
        &base,
        &with_track(Property::Translation, Interpolation::Linear),
    );
    assert_eq!(
        read_patched(&base, at, 9),
        Err(CookedError::Malformed {
            what: "an interpolation"
        })
    );
}

#[test]
fn a_float_that_is_not_finite_is_refused() {
    let a = with_material(Material {
        metallic: 1.0,
        ..Material::default()
    });
    let b = with_material(Material {
        metallic: f32::from_bits(1.0_f32.to_bits() + 1),
        ..Material::default()
    });
    // The two floats differ in their lowest byte, which is the first
    // byte of the little-endian word.
    let at = first_difference(&a, &b);
    let bytes = cooked::write(&a);
    let broken = repack(&bytes, |payload| {
        payload[at..at + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    });
    assert_eq!(cooked::read(&broken), Err(CookedError::NotFinite));
}

#[test]
fn a_file_that_disagrees_with_its_header_is_refused() {
    let scene = rich::rich_scene();
    let bytes = cooked::write(&scene);

    assert_eq!(
        cooked::read(b"nothing like it"),
        Err(CookedError::NotCooked)
    );
    assert!(!cooked::looks_like(b"RENEW"));

    let short = &bytes[..10];
    assert!(matches!(
        cooked::read(short),
        Err(CookedError::Length { needs: 24, .. })
    ));
    assert!(matches!(
        cooked::read(&bytes[..bytes.len() - 1]),
        Err(CookedError::Length { .. })
    ));

    let mut flipped = bytes.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0xff;
    assert!(matches!(
        cooked::read(&flipped),
        Err(CookedError::Checksum { stored, computed }) if stored != computed
    ));

    let extra = repack(&bytes, |payload| payload.push(0));
    assert_eq!(
        cooked::read(&extra),
        Err(CookedError::Malformed {
            what: "bytes after the last table"
        })
    );

    // A payload cut inside a table reaches the length check of the row
    // reader, not the header's.
    let cut = repack(&bytes, |payload| payload.truncate(payload.len() / 2));
    assert!(matches!(
        cooked::read(&cut),
        Err(CookedError::Length { .. })
    ));
}

#[test]
fn tables_that_decode_but_disagree_are_refused_as_a_scene() {
    let scene = Scene {
        nodes: vec![Node {
            mesh: Some(3),
            ..Node::default()
        }],
        ..Scene::default()
    };
    let error = cooked::read(&cooked::write(&scene)).unwrap_err();
    assert_eq!(
        error,
        CookedError::Scene(SceneError::Index {
            table: "meshes",
            index: 3,
            count: 0
        })
    );
}

#[test]
fn every_refusal_says_what_it_found() {
    let cases = [
        (
            CookedError::NotCooked,
            "these bytes do not begin with the cooked model magic",
        ),
        (
            CookedError::Version { found: 7 },
            "cooked model version 7, and this reader knows version 1",
        ),
        (
            CookedError::Length {
                needs: 30,
                available: 10,
            },
            "30 bytes are needed and 10 are there",
        ),
        (
            CookedError::Checksum {
                stored: 1,
                computed: 2,
            },
            "the payload's checksum is 0x00000002 and the header says 0x00000001",
        ),
        (
            CookedError::Malformed { what: "a thing" },
            "`a thing` holds a value it cannot have",
        ),
        (
            CookedError::NotFinite,
            "a float in the model is not a finite number",
        ),
        (
            CookedError::Scene(SceneError::Hierarchy { node: 4 }),
            "the model is inconsistent: node 4 has parent and child links that disagree or loop",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}
