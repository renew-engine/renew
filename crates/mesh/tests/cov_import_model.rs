#![allow(
    clippy::assert_is_empty,
    clippy::format_push_string,
    clippy::field_reassign_with_default
)]
//! `import::model` on the older formats: what it makes of a material library
//! that is missing, unreadable or names textures, and of formats that carry
//! no materials at all.

#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use renew_mesh::MeshError;
use renew_mesh::import::{self, ImportLimits, ImportOptions};
use renew_mesh::pbr::Alpha;

const TRIANGLE_OBJ_HEAD: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 1 1 0\n";

/// An OBJ with one triangle per material name, all over the same corners.
fn obj_using(libraries: &[&str], materials: &[&str]) -> Vec<u8> {
    let mut text = String::from(TRIANGLE_OBJ_HEAD);
    for library in libraries {
        text.push_str(&format!("mtllib {library}\n"));
    }
    for name in materials {
        text.push_str(&format!("usemtl {name}\nf 1 2 3\n"));
    }
    text.into_bytes()
}

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2];
const KTX2: &[u8] = &[
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A, 9,
];

#[test]
fn a_material_library_that_cannot_be_used_is_reported_not_fatal() {
    let obj = obj_using(
        &["good.mtl", "bad.mtl", "gone.mtl"],
        &["red", "ghost", "glass"],
    );
    let mut asked = Vec::new();
    let scene = import::model(&obj, &ImportOptions::default(), &mut |name| {
        asked.push(name.to_owned());
        match name {
            "good.mtl" => Some(
                b"newmtl red\nKd 1 0 0\nKe 0.5 0.5 0.5\nNs 98\n\nnewmtl glass\nd 0.5\n".to_vec(),
            ),
            "bad.mtl" => Some(b"Kd 1 0 0\n".to_vec()),
            _ => None,
        }
    })
    .expect("the model imports");

    assert_eq!(asked, ["good.mtl", "bad.mtl", "gone.mtl"]);
    let notes = &scene.report.notes;
    assert!(
        notes
            .iter()
            .any(|note| note.starts_with("material library `bad.mtl` was not read"))
    );
    assert!(
        notes
            .iter()
            .any(|note| note == "material library `gone.mtl` was not supplied")
    );

    assert_eq!(scene.materials.len(), 3);
    assert_eq!(scene.materials[0].name.as_deref(), Some("red"));
    assert_eq!(scene.materials[0].base_color[0], 1.0);
    assert!(scene.materials[0].emissive[0] > 0.0);
    // A material the libraries do not define is kept by name with defaults.
    assert_eq!(scene.materials[1].name.as_deref(), Some("ghost"));
    assert_eq!(scene.materials[1].metallic, 0.0);
    assert_eq!(scene.materials[1].base_color, [1.0; 4]);
    assert_eq!(scene.materials[2].alpha, Alpha::Blend);
    assert_eq!(scene.materials[2].base_color[3], 0.5);
}

#[test]
fn textures_of_a_material_are_fetched_once_and_typed_by_content_or_name() {
    // Each material takes its diffuse map from a different file.
    let files: [(&str, Option<&[u8]>); 8] = [
        ("a.png", Some(PNG)),
        ("b.ktx2", Some(KTX2)),
        ("c.dds", Some(b"DDS payload")),
        ("d.gif", Some(b"GIF89a")),
        ("e.bmp", Some(b"BM....")),
        ("f.webp", None),
        ("g.tga", None),
        ("h.unknown", None),
    ];
    let mut library = String::new();
    for (index, (name, _)) in files.iter().enumerate() {
        library.push_str(&format!("newmtl m{index}\nmap_Kd {name}\n"));
    }
    // A material that names a file already taken reuses its image.
    library.push_str("newmtl again\nmap_Kd a.png\n");
    let names: Vec<String> = (0..files.len()).map(|i| format!("m{i}")).collect();
    let mut used: Vec<&str> = names.iter().map(String::as_str).collect();
    used.push("again");
    let obj = obj_using(&["lib.mtl"], &used);

    let mut fetches = Vec::new();
    let scene = import::model(&obj, &ImportOptions::default(), &mut |name| {
        if name == "lib.mtl" {
            return Some(library.clone().into_bytes());
        }
        fetches.push(name.to_owned());
        files
            .iter()
            .find(|(file, _)| *file == name)
            .and_then(|(_, bytes)| bytes.map(<[u8]>::to_vec))
    })
    .expect("the model imports");

    assert_eq!(fetches.len(), 8, "a.png is asked for once, not twice");
    assert_eq!(scene.images.len(), 8);
    let media: Vec<Option<&str>> = scene
        .images
        .iter()
        .map(|image| image.media_type.as_deref())
        .collect();
    assert_eq!(
        media,
        [
            Some("image/png"),
            Some("image/ktx2"),
            Some("image/vnd-ms.dds"),
            Some("image/gif"),
            Some("image/bmp"),
            Some("image/webp"),
            Some("image/x-tga"),
            None,
        ]
    );
    assert_eq!(scene.images[0].bytes, PNG);
    assert!(scene.images[5].bytes.is_empty());
    assert_eq!(
        scene.report.missing_images,
        ["f.webp", "g.tga", "h.unknown"]
    );
    let first = scene.materials[0].base_color_texture.expect("a texture");
    let again = scene.materials[8].base_color_texture.expect("a texture");
    assert_eq!(scene.textures[first.texture as usize].image, Some(0));
    assert_eq!(scene.textures[again.texture as usize].image, Some(0));
}

#[test]
fn normal_maps_are_kept_and_height_maps_and_the_rest_are_left_out() {
    let library = "newmtl m\nnorm n.png\nmap_bump h.png\nmap_Ks s.png\nmap_Kd d.png\n";
    let obj = obj_using(&["lib.mtl"], &["m"]);
    let scene = import::model(&obj, &ImportOptions::default(), &mut |name| {
        if name == "lib.mtl" {
            Some(library.as_bytes().to_vec())
        } else {
            Some(PNG.to_vec())
        }
    })
    .expect("the model imports");

    let material = &scene.materials[0];
    assert!(material.normal_texture.is_some());
    assert!(material.base_color_texture.is_some());
    assert!(material.metallic_roughness_texture.is_none());
    assert_eq!(scene.images.len(), 2, "only the normal and diffuse maps");
    assert!(
        scene
            .report
            .notes
            .iter()
            .any(|note| note.contains("bump (height) map was not imported"))
    );
}

#[test]
fn an_image_past_the_limit_or_not_asked_for_comes_back_without_bytes() {
    let library = "newmtl m\nmap_Kd big.png\n";
    let obj = obj_using(&["lib.mtl"], &["m"]);
    let mut resolver = |name: &str| {
        if name == "lib.mtl" {
            Some(library.as_bytes().to_vec())
        } else {
            Some(PNG.to_vec())
        }
    };

    let small = ImportOptions {
        limits: ImportLimits {
            max_image_bytes: 4,
            ..ImportLimits::default()
        },
        ..ImportOptions::default()
    };
    let scene = import::model(&obj, &small, &mut resolver).expect("imports");
    assert!(scene.images[0].bytes.is_empty());
    assert_eq!(scene.report.missing_images, ["big.png"]);

    let dropped = ImportOptions {
        keep_images: false,
        ..ImportOptions::default()
    };
    let scene = import::model(&obj, &dropped, &mut resolver).expect("imports");
    assert!(scene.images[0].bytes.is_empty());
    assert_eq!(scene.images[0].uri.as_deref(), Some("big.png"));
    assert!(scene.report.missing_images.is_empty());
}

#[test]
fn a_file_of_materials_alone_has_no_geometry_and_stl_needs_no_materials() {
    let error = import::model(
        b"newmtl red\nKd 1 0 0\n",
        &ImportOptions::default(),
        &mut |_| None,
    )
    .expect_err("a library is not a model");
    assert!(matches!(error, MeshError::NoGeometry));

    let stl = b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\n\
                vertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
    let scene = import::model(stl, &ImportOptions::default(), &mut |_| None).expect("imports");
    assert_eq!(scene.meshes[0].positions.len(), 3);
    assert_eq!(scene.materials.len(), 1, "one default material");
    assert_eq!(scene.materials[0].metallic, 0.0);
}

#[test]
fn an_image_that_cannot_be_had_is_typed_by_the_extension_of_its_name() {
    let names = ["a.ktx2", "b.dds", "c.bmp", "d.gif"];
    let mut library = String::new();
    for (index, name) in names.iter().enumerate() {
        library.push_str(&format!(
            "newmtl m{index}
map_Kd {name}
"
        ));
    }
    let used = ["m0", "m1", "m2", "m3"];
    let obj = obj_using(&["lib.mtl"], &used);
    let scene = import::model(&obj, &ImportOptions::default(), &mut |name| {
        (name == "lib.mtl").then(|| library.clone().into_bytes())
    })
    .expect("imports");
    let media: Vec<_> = scene
        .images
        .iter()
        .map(|image| image.media_type.as_deref())
        .collect();
    assert_eq!(
        media,
        [
            Some("image/ktx2"),
            Some("image/vnd-ms.dds"),
            Some("image/bmp"),
            Some("image/gif")
        ]
    );
}

#[test]
fn an_opaque_material_stays_opaque_and_the_missing_image_list_has_a_ceiling() {
    let mut library = String::from(
        "newmtl solid
d 1.0
",
    );
    let mut used = vec!["solid".to_owned()];
    for index in 0..4100 {
        library.push_str(&format!(
            "newmtl m{index}
map_Kd t{index}.png
"
        ));
        used.push(format!("m{index}"));
    }
    let names: Vec<&str> = used.iter().map(String::as_str).collect();
    let obj = obj_using(&["lib.mtl"], &names);
    let scene = import::model(&obj, &ImportOptions::default(), &mut |name| {
        (name == "lib.mtl").then(|| library.clone().into_bytes())
    })
    .expect("imports");
    assert_eq!(scene.materials[0].alpha, Alpha::Opaque);
    assert_eq!(scene.report.missing_images.len(), 4096);
    assert_eq!(scene.images.len(), 4100);
}
