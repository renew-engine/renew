//! Textures, atlases, font atlases and file facts: thin faces over
//! `renew-image`, `renew-font`, `renew-audio`, `renew-mesh` and the pack
//! format.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use renew_image::texture::{Texture, TextureFormat};
use renew_image::{Image, PixelFormat};

use super::{
    Context, MAX_INPUT_BYTES, Outcome, TaskError, field, number, parse_number, parse_size,
    read_capped, string, write_file,
};
use crate::cli::Options;
use crate::json::Value;

fn image_error(path: &Path, error: impl core::fmt::Display) -> TaskError {
    TaskError::new(format!("{}: {error}", path.display()))
}

/// The lower-case extension of `path`.
fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn format_name(format: TextureFormat) -> String {
    match format {
        TextureFormat::Pixels(pixels) => format!("{pixels:?}"),
        other => format!("{other:?}"),
    }
}

/// Decode any image or texture file to its first surface.
fn read_image(path: &Path) -> Result<Image, TaskError> {
    let bytes = read_capped(path, MAX_INPUT_BYTES)?;
    let texture = renew_image::texture::decode_texture(&bytes).map_err(|e| image_error(path, e))?;
    texture.to_image().map_err(|e| image_error(path, e))
}

/// Encode one image by the extension of `out`.
fn encode_by_extension(image: &Image, out: &Path) -> Result<Vec<u8>, TaskError> {
    let eight_bit = || {
        if image.format().is_float() {
            image.to_rgba8()
        } else {
            image.clone()
        }
    };
    let encoded = match extension(out).as_str() {
        "png" => {
            let image = eight_bit();
            renew_image::encode_png(&image)
        }
        "tga" => renew_image::encode_tga(&image.to_rgba8(), true),
        "bmp" => renew_image::encode_bmp(&image.to_rgba8()),
        "qoi" => renew_image::encode_qoi(&image.to_rgba8()),
        "hdr" => renew_image::encode_hdr(image),
        "exr" => renew_image::encode_exr(image),
        "dds" => Texture::from_mips(core::slice::from_ref(image))
            .and_then(|texture| renew_image::texture::encode_dds(&texture)),
        other => {
            return Err(TaskError::new(format!(
                "--out {}: `.{other}` is not a format this writes (.png .tga .bmp .qoi .hdr .exr .dds)",
                out.display()
            )));
        }
    };
    encoded.map_err(|error| image_error(out, error))
}

/// `renew texture`.
///
/// # Errors
///
/// When the input cannot be read or decoded, a flag value is malformed,
/// mips or compression are asked for without `.dds`, or the output
/// cannot be written.
pub fn texture(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let out = context.path(options.value("--out").unwrap_or_default());
    let mips = options.switch("--mips");
    let compress = options.value("--compress");
    if (mips || compress.is_some()) && extension(&out) != "dds" {
        return Err(TaskError::new(
            "--mips and --compress write a DDS texture: give --out a .dds name",
        ));
    }
    let mut image = read_image(&from)?;
    let source_size = (image.width(), image.height());
    if options.switch("--linear") {
        image.set_srgb(false);
    }
    if let Some(size) = options.value("--resize") {
        let (width, height) = parse_size(size, "--resize")?;
        if width > 16384 || height > 16384 {
            return Err(TaskError::new("--resize: at most 16384 pixels a side"));
        }
        image = renew_image::ops::resize(&image, width, height, renew_image::ops::Filter::Lanczos3)
            .map_err(|error| image_error(&from, error))?;
    }
    let bytes;
    let mut levels = 1_usize;
    let mut format_text = format!("{:?}", image.format());
    if mips || compress.is_some() {
        let chain = if mips {
            let mut mip_options = renew_image::ops::MipOptions::default();
            if options.switch("--linear") {
                mip_options.kind = renew_image::ops::MipKind::Data;
            }
            renew_image::ops::mip_chain(&image, &mip_options).map_err(|e| image_error(&from, e))?
        } else {
            vec![image.clone()]
        };
        levels = chain.len();
        let texture = match compress {
            None => Texture::from_mips(&chain).map_err(|e| image_error(&from, e))?,
            Some(kind) => {
                let format = match kind {
                    "bc1" => TextureFormat::Bc1,
                    "bc3" => TextureFormat::Bc3,
                    "bc4" => TextureFormat::Bc4,
                    "bc5" => TextureFormat::Bc5,
                    other => {
                        return Err(TaskError::new(format!(
                            "--compress {other}: the formats are bc1, bc3, bc4 and bc5"
                        )));
                    }
                };
                // Block compression reads 8-bit pixels.
                let eight: Vec<Image> = chain
                    .iter()
                    .map(|level| {
                        if level.format().is_float()
                            || level.format() == PixelFormat::Rgba16
                            || level.format() == PixelFormat::R16
                        {
                            let mut converted = level.to_rgba8();
                            converted.set_srgb(level.is_srgb());
                            converted
                        } else {
                            level.clone()
                        }
                    })
                    .collect();
                renew_image::bc::compress_chain(&eight, format)
                    .map_err(|e| image_error(&from, e))?
            }
        };
        format_text = format_name(texture.format);
        bytes = renew_image::texture::encode_dds(&texture).map_err(|e| image_error(&out, e))?;
    } else {
        bytes = encode_by_extension(&image, &out)?;
    }
    write_file(&out, &bytes)?;
    let text = format!(
        "{} ({}x{}) -> {} ({}x{}, {format_text}, {levels} level{}, {} bytes)\n",
        from.display(),
        source_size.0,
        source_size.1,
        out.display(),
        image.width(),
        image.height(),
        if levels == 1 { "" } else { "s" },
        bytes.len()
    );
    Ok(Outcome::ok(
        text,
        vec![
            field("from", string(from.display().to_string())),
            field("out", string(out.display().to_string())),
            field("width", Value::Number(i64::from(image.width()))),
            field("height", Value::Number(i64::from(image.height()))),
            field("format", string(format_text)),
            field("srgb", Value::Bool(image.is_srgb())),
            field("levels", number(levels)),
            field("bytes", number(bytes.len())),
        ],
    ))
}

/// The image files of a directory tree, sorted by relative name.
fn image_files(root: &Path) -> Result<Vec<(String, PathBuf)>, TaskError> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| TaskError::new(format!("cannot read {}: {error}", dir.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let joined = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if path.is_dir() {
                pending.push((path, joined));
            } else if matches!(
                extension(&path).as_str(),
                "png" | "jpg" | "jpeg" | "tga" | "bmp" | "qoi"
            ) {
                found.push((joined, path));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// `renew atlas`.
///
/// # Errors
///
/// When the directory holds no images, an image cannot be decoded, the
/// images do not fit, or an output cannot be written.
pub fn atlas(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let out = context.path(options.value("--out").unwrap_or_default());
    if !from.is_dir() {
        return Err(TaskError::new(format!(
            "{} is not a directory",
            from.display()
        )));
    }
    let files = image_files(&from)?;
    if files.is_empty() {
        return Err(TaskError::new(format!(
            "{} holds no PNG, JPEG, TGA, BMP or QOI images",
            from.display()
        )));
    }
    if files.len() > 65536 {
        return Err(TaskError::new("more than 65536 images in one atlas"));
    }
    let mut images = Vec::with_capacity(files.len());
    for (_, path) in &files {
        images.push(read_image(path)?.to_rgba8());
    }
    let mut atlas_options = renew_image::atlas::AtlasOptions::default();
    if let Some(size) = options.value("--max-size") {
        let (width, height) = parse_size(size, "--max-size")?;
        atlas_options.max_size = width.max(height).min(16384);
    }
    atlas_options.padding = parse_number(options.value("--padding"), "--padding", 1_u32)?.min(64);
    let references: Vec<&Image> = images.iter().collect();
    let built = renew_image::atlas::build_atlas(&references, &atlas_options)
        .map_err(|error| TaskError::new(format!("{}: {error}", from.display())))?;
    let png = renew_image::encode_png(&built.image).map_err(|e| image_error(&out, e))?;
    write_file(&out, &png)?;
    let entries: Vec<Value> = files
        .iter()
        .zip(&built.rects)
        .map(|((name, _), rect)| {
            Value::Object(vec![
                field("name", string(name)),
                field("x", Value::Number(i64::from(rect.x))),
                field("y", Value::Number(i64::from(rect.y))),
                field("width", Value::Number(i64::from(rect.width))),
                field("height", Value::Number(i64::from(rect.height))),
            ])
        })
        .collect();
    let table = Value::Object(vec![
        field("schema_version", Value::Number(1)),
        field("image", string(out.display().to_string())),
        field("width", Value::Number(i64::from(built.image.width()))),
        field("height", Value::Number(i64::from(built.image.height()))),
        field("entries", Value::Array(entries.clone())),
    ]);
    if let Some(table_path) = options.value("--table") {
        write_file(&context.path(table_path), table.render().as_bytes())?;
    }
    let text = format!(
        "packed {} images into {} ({}x{})\n",
        files.len(),
        out.display(),
        built.image.width(),
        built.image.height()
    );
    Ok(Outcome::ok(
        text,
        vec![
            field("out", string(out.display().to_string())),
            field("width", Value::Number(i64::from(built.image.width()))),
            field("height", Value::Number(i64::from(built.image.height()))),
            field("entries", Value::Array(entries)),
        ],
    ))
}

/// `renew font-bake`.
#[expect(
    clippy::too_many_lines,
    reason = "flag checks, the bake, the picture and the table, in order"
)]
///
/// # Errors
///
/// When the font cannot be read, a flag value is malformed, the glyphs do
/// not fit the atlas, or an output cannot be written.
pub fn font_bake(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    use renew_font::{AtlasConfig, FontLibrary, GlyphAtlas, GlyphKey};

    let from = context.path(options.value("--from").unwrap_or_default());
    let out = context.path(options.value("--out").unwrap_or_default());
    let size: f32 = parse_number(options.value("--size"), "--size", 32.0_f32)?;
    if !(4.0..=512.0).contains(&size) {
        return Err(TaskError::new("--size: 4 to 512 pixels per em"));
    }
    let spread: f32 = parse_number(options.value("--spread"), "--spread", 4.0_f32)?;
    if !(1.0..=64.0).contains(&spread) {
        return Err(TaskError::new("--spread: 1 to 64 texels"));
    }
    let (width, height) = parse_size(options.value("--atlas").unwrap_or("512x512"), "--atlas")?;
    if width > 8192 || height > 8192 {
        return Err(TaskError::new("--atlas: at most 8192 texels a side"));
    }
    let mode = options.value("--mode").unwrap_or("coverage");
    let config = match mode {
        "coverage" => AtlasConfig::coverage(width, height),
        "sdf" => AtlasConfig::sdf(width, height, size, spread),
        "msdf" => AtlasConfig::msdf(width, height, size, spread),
        other => {
            return Err(TaskError::new(format!(
                "--mode {other}: the modes are coverage, sdf and msdf"
            )));
        }
    };
    let default_chars: String = (' '..='~').collect();
    let chars = options
        .value("--chars")
        .map_or(default_chars, ToString::to_string);
    if chars.chars().count() > 65536 {
        return Err(TaskError::new("--chars: at most 65536 characters"));
    }
    let bytes = read_capped(&from, 256 << 20)?;
    let mut library = FontLibrary::new();
    let face_id = library
        .load(bytes)
        .map_err(|error| TaskError::new(format!("{}: {error}", from.display())))?;
    let Some(face) = library.face(face_id) else {
        return Err(TaskError::new("the font loaded but cannot be looked up"));
    };
    let scale = face.scale(size);
    let family = face.full_name().to_string();
    let mut atlas = GlyphAtlas::new(config);
    atlas.begin_frame();
    let mut glyphs = Vec::new();
    let mut missing = Vec::new();
    let mut dropped = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for ch in chars.chars() {
        if !seen.insert(ch) {
            continue;
        }
        let Some(face) = library.face(face_id) else {
            break;
        };
        let Some(glyph) = face.glyph(ch) else {
            missing.push(ch);
            continue;
        };
        let advance = face.advance(glyph) * scale;
        let key = GlyphKey {
            face: face_id,
            glyph,
            size,
            subpixel_x: 0.0,
        };
        let placed = atlas.glyph(&library, key);
        if placed.is_none() && ch != ' ' && atlas.dropped_glyphs() > 0 {
            dropped.push(ch);
        }
        glyphs.push((ch, advance, placed));
    }
    if !dropped.is_empty() {
        return Err(TaskError::new(format!(
            "{} glyphs did not fit a {width}x{height} atlas at {size} px; pass a larger --atlas \
             or a smaller --size",
            dropped.len()
        )));
    }
    let channels = atlas.channels();
    let pixels = atlas.pixels();
    let image = if channels == 3 {
        let mut rgba = Vec::with_capacity(pixels.len() / 3 * 4);
        for texel in pixels.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[texel[0], texel[1], texel[2], 255]);
        }
        Image::from_raw(
            atlas.width(),
            atlas.height(),
            PixelFormat::Rgba8,
            false,
            rgba,
        )
    } else {
        Image::from_raw(
            atlas.width(),
            atlas.height(),
            PixelFormat::R8,
            false,
            pixels.to_vec(),
        )
    }
    .map_err(|error| image_error(&out, error))?;
    let png = renew_image::encode_png(&image).map_err(|e| image_error(&out, e))?;
    write_file(&out, &png)?;

    let line = library.face(face_id).map(|face| face.line_metrics(size));
    let entries: Vec<Value> = glyphs
        .iter()
        .map(|(ch, advance, placed)| {
            let mut fields = vec![
                field("char", string(ch.to_string())),
                field("codepoint", Value::Number(i64::from(u32::from(*ch)))),
                field("advance", Value::Float(f64::from(*advance))),
            ];
            if let Some(glyph) = placed {
                fields.extend([
                    field("x", Value::Number(i64::from(glyph.rect.x))),
                    field("y", Value::Number(i64::from(glyph.rect.y))),
                    field("width", Value::Number(i64::from(glyph.rect.width))),
                    field("height", Value::Number(i64::from(glyph.rect.height))),
                    field("left", Value::Float(f64::from(glyph.left))),
                    field("top", Value::Float(f64::from(glyph.top))),
                    field("quad_width", Value::Float(f64::from(glyph.width))),
                    field("quad_height", Value::Float(f64::from(glyph.height))),
                    field(
                        "distance_range",
                        Value::Float(f64::from(glyph.distance_range)),
                    ),
                ]);
            }
            Value::Object(fields)
        })
        .collect();
    let mut table_fields = vec![
        field("schema_version", Value::Number(1)),
        field("font", string(&family)),
        field("image", string(out.display().to_string())),
        field("mode", string(mode)),
        field("size", Value::Float(f64::from(size))),
        field("width", Value::Number(i64::from(atlas.width()))),
        field("height", Value::Number(i64::from(atlas.height()))),
    ];
    if let Some(line) = line {
        table_fields.push(field("ascent", Value::Float(f64::from(line.ascent))));
        table_fields.push(field("descent", Value::Float(f64::from(line.descent))));
        table_fields.push(field("line_gap", Value::Float(f64::from(line.line_gap))));
    }
    table_fields.push(field("glyphs", Value::Array(entries.clone())));
    if let Some(table_path) = options.value("--table") {
        let table = Value::Object(table_fields.clone());
        write_file(&context.path(table_path), table.render().as_bytes())?;
    }
    let mut text = format!(
        "baked {} glyphs of {family} at {size} px ({mode}) into {} ({}x{})\n",
        glyphs.len(),
        out.display(),
        atlas.width(),
        atlas.height()
    );
    if !missing.is_empty() {
        let _ = writeln!(
            text,
            "the font has no glyph for {} of the characters: {}",
            missing.len(),
            missing.iter().take(40).collect::<String>()
        );
    }
    let mut fields = vec![
        field("out", string(out.display().to_string())),
        field("glyph_count", number(glyphs.len())),
        field(
            "missing",
            Value::Array(missing.iter().map(|ch| string(ch.to_string())).collect()),
        ),
    ];
    fields.extend(
        table_fields
            .into_iter()
            .filter(|(key, _)| key != "schema_version" && key != "image"),
    );
    Ok(Outcome::ok(text, fields))
}

/// The header facts of an image or texture file.
fn image_facts(bytes: &[u8], path: &Path) -> Result<(String, Vec<(String, Value)>), TaskError> {
    let format = renew_image::sniff(bytes)
        .map(|format| format!("{format:?}"))
        .ok_or_else(|| {
            TaskError::new(format!(
                "{}: not an image format this reads",
                path.display()
            ))
        })?;
    let texture = renew_image::texture::decode_texture(bytes).map_err(|e| image_error(path, e))?;
    let channels = match texture.format {
        TextureFormat::Pixels(pixels) => i64::try_from(pixels.channels()).unwrap_or(4),
        TextureFormat::Bc4 => 1,
        TextureFormat::Bc5 => 2,
        _ => 4,
    };
    let text = format!(
        "{}: {format}, {}x{}, {}, {} mip level{}, {} layer{}{}{}\n",
        path.display(),
        texture.width,
        texture.height,
        format_name(texture.format),
        texture.mip_levels,
        if texture.mip_levels == 1 { "" } else { "s" },
        texture.layers,
        if texture.layers == 1 { "" } else { "s" },
        if texture.cube { ", cube map" } else { "" },
        if texture.srgb { ", sRGB" } else { ", linear" }
    );
    Ok((
        text,
        vec![
            field("kind", string("image")),
            field("file_format", string(format)),
            field("width", Value::Number(i64::from(texture.width))),
            field("height", Value::Number(i64::from(texture.height))),
            field("pixel_format", string(format_name(texture.format))),
            field("channels", Value::Number(channels)),
            field("srgb", Value::Bool(texture.srgb)),
            field("mip_levels", Value::Number(i64::from(texture.mip_levels))),
            field("layers", Value::Number(i64::from(texture.layers))),
            field("cube", Value::Bool(texture.cube)),
        ],
    ))
}

/// The facts of a WAV file.
fn audio_facts(bytes: &[u8], path: &Path) -> Result<(String, Vec<(String, Value)>), TaskError> {
    let info = renew_audio::wave::info(bytes).map_err(|error| image_error(path, error))?;
    let seconds = if info.sample_rate == 0 {
        0.0
    } else {
        // Exact below 2^53 frames: over four thousand years at 64 kHz.
        #[expect(clippy::cast_precision_loss, reason = "a duration for display")]
        let frames = info.frames as f64;
        frames / f64::from(info.sample_rate)
    };
    let text = format!(
        "{}: WAV {:?}, {} channel{}, {} Hz, {} frames ({seconds:.3} s){}{}\n",
        path.display(),
        info.encoding,
        info.channels,
        if info.channels == 1 { "" } else { "s" },
        info.sample_rate,
        info.frames,
        info.loop_region
            .map_or_else(String::new, |(start, end)| format!(", loop {start}..{end}")),
        if info.markers.is_empty() {
            String::new()
        } else {
            format!(", {} markers", info.markers.len())
        }
    );
    Ok((
        text,
        vec![
            field("kind", string("audio")),
            field("file_format", string("wav")),
            field("encoding", string(format!("{:?}", info.encoding))),
            field("channels", Value::Number(i64::from(info.channels))),
            field("sample_rate", Value::Number(i64::from(info.sample_rate))),
            field(
                "frames",
                Value::Number(i64::try_from(info.frames).unwrap_or(i64::MAX)),
            ),
            field("seconds", Value::Float(seconds)),
            field(
                "loop",
                info.loop_region.map_or(Value::Null, |(start, end)| {
                    Value::Array(vec![
                        Value::Number(i64::try_from(start).unwrap_or(i64::MAX)),
                        Value::Number(i64::try_from(end).unwrap_or(i64::MAX)),
                    ])
                }),
            ),
            field("markers", number(info.markers.len())),
        ],
    ))
}

/// `renew image-info`.
///
/// # Errors
///
/// When the file cannot be read or is not an image this reads.
pub fn image_info(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let bytes = read_capped(&from, MAX_INPUT_BYTES)?;
    let (text, fields) = image_facts(&bytes, &from)?;
    Ok(Outcome::ok(text, fields))
}

/// `renew audio-info`.
///
/// # Errors
///
/// When the file cannot be read or is not a WAV file this reads.
pub fn audio_info(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let bytes = read_capped(&from, MAX_INPUT_BYTES)?;
    let (text, fields) = audio_facts(&bytes, &from)?;
    Ok(Outcome::ok(text, fields))
}

/// `renew asset-info`: identify by content, then report.
#[expect(clippy::too_many_lines, reason = "one arm per kind of file")]
///
/// # Errors
///
/// When the file cannot be read, or its content is recognised but
/// malformed.
pub fn asset_info(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let bytes = read_capped(&from, MAX_INPUT_BYTES)?;
    let size = field("bytes", number(bytes.len()));
    let (text, mut fields) =
        if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
            audio_facts(&bytes, &from)?
        } else if bytes.starts_with(b"OggS") {
            (
                format!(
                    "{}: an Ogg container (Vorbis or Opus audio); no reader for it here\n",
                    from.display()
                ),
                vec![
                    field("kind", string("audio")),
                    field("file_format", string("ogg")),
                ],
            )
        } else if renew_image::sniff(&bytes).is_some() {
            image_facts(&bytes, &from)?
        } else if renew_asset::IndexedPack::is_indexed(&bytes) {
            let pack =
                renew_asset::IndexedPack::parse(&bytes).map_err(|e| image_error(&from, e))?;
            let raw: u64 = pack.entries().iter().map(|entry| entry.raw_len).sum();
            let stored: u64 = pack.entries().iter().map(|entry| entry.stored_len).sum();
            (
                format!(
                    "{}: an indexed asset pack, {} entries, {raw} bytes ({stored} stored)\n",
                    from.display(),
                    pack.len()
                ),
                vec![
                    field("kind", string("pack")),
                    field("file_format", string("indexed-pack")),
                    field("entries", number(pack.len())),
                    field(
                        "raw_bytes",
                        Value::Number(i64::try_from(raw).unwrap_or(i64::MAX)),
                    ),
                    field(
                        "stored_bytes",
                        Value::Number(i64::try_from(stored).unwrap_or(i64::MAX)),
                    ),
                ],
            )
        } else if let Ok(pack) = renew_asset::Pack::read(&bytes) {
            (
                format!(
                    "{}: an asset pack, {} entries\n",
                    from.display(),
                    pack.len()
                ),
                vec![
                    field("kind", string("pack")),
                    field("file_format", string("pack")),
                    field("entries", number(pack.len())),
                ],
            )
        } else if renew_mesh::cooked::looks_like(&bytes) {
            let scene = renew_mesh::cooked::read(&bytes).map_err(|e| image_error(&from, e))?;
            (
                format!(
                    "{}: a cooked model, {} meshes, {} nodes, {} materials, {} skins, {} clips\n",
                    from.display(),
                    scene.meshes.len(),
                    scene.nodes.len(),
                    scene.materials.len(),
                    scene.skins.len(),
                    scene.clips.len()
                ),
                vec![
                    field("kind", string("model")),
                    field("file_format", string("cooked")),
                    field("meshes", number(scene.meshes.len())),
                    field("nodes", number(scene.nodes.len())),
                    field("materials", number(scene.materials.len())),
                    field("skins", number(scene.skins.len())),
                    field("clips", number(scene.clips.len())),
                ],
            )
        } else if is_font(&bytes) {
            let face = renew_font::Face::parse(bytes.clone()).map_err(|e| image_error(&from, e))?;
            (
                format!(
                    "{}: a font, {} ({} glyphs, {} units per em)\n",
                    from.display(),
                    face.full_name(),
                    face.glyph_count(),
                    face.units_per_em()
                ),
                vec![
                    field("kind", string("font")),
                    field("family", string(face.family_name())),
                    field("style", string(face.style_name())),
                    field("glyphs", Value::Number(i64::from(face.glyph_count()))),
                    field(
                        "units_per_em",
                        Value::Number(i64::from(face.units_per_em())),
                    ),
                ],
            )
        } else {
            let found = renew_mesh::format::detect(&bytes);
            match found.read(&bytes) {
                Some(Ok(mesh)) => (
                    format!(
                        "{}: a {} model, {} triangles\n",
                        from.display(),
                        found.name(),
                        mesh.triangles()
                    ),
                    vec![
                        field("kind", string("model")),
                        field("file_format", string(found.name())),
                        field("triangles", number(mesh.triangles())),
                    ],
                ),
                Some(Err(refusal)) => {
                    return Err(TaskError::new(format!(
                        "{}: read as {} and refused: {refusal}",
                        from.display(),
                        found.name()
                    )));
                }
                None => (
                    format!(
                        "{}: not a format renew reads ({} bytes)\n",
                        from.display(),
                        bytes.len()
                    ),
                    vec![field("kind", string("unknown"))],
                ),
            }
        };
    fields.push(field("path", string(from.display().to_string())));
    fields.push(size);
    Ok(Outcome::ok(text, fields))
}

/// Read a model and write it in the engine's own form: the cooked model
/// (hierarchy, materials, skins, clips) or, with `cooked == false`, the
/// canonical single-mesh blob.
///
/// # Errors
///
/// When the file cannot be read or a reader refuses it, `from` and `out`
/// name the same file, or the output cannot be written.
pub fn import_model(from: &Path, out: &Path, cooked: bool) -> Result<Outcome, TaskError> {
    if from == out {
        return Err(TaskError::new(
            "the input and output name the same file; writing would destroy the model",
        ));
    }
    let bytes = read_capped(from, MAX_INPUT_BYTES)?;
    let found = renew_mesh::format::detect(&bytes);
    let format = found.name();
    let (written, mut fields) = if cooked {
        let folder = from
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let mut resolver = |name: &str| -> Option<Vec<u8>> {
            let inside = renew_mesh::import::inside(name)?;
            std::fs::read(folder.join(inside)).ok()
        };
        let scene = renew_mesh::import::model(
            &bytes,
            &renew_mesh::import::ImportOptions::default(),
            &mut resolver,
        )
        .map_err(|error| image_error(from, error))?;
        let triangles: usize = scene.meshes.iter().map(|mesh| mesh.indices.len() / 3).sum();
        (
            renew_mesh::cooked::write(&scene),
            vec![
                field("output", string("cooked")),
                field("meshes", number(scene.meshes.len())),
                field("nodes", number(scene.nodes.len())),
                field("materials", number(scene.materials.len())),
                field("skins", number(scene.skins.len())),
                field("clips", number(scene.clips.len())),
                field("images", number(scene.images.len())),
                field("triangles", number(triangles)),
                field(
                    "notes",
                    Value::Array(
                        scene
                            .report
                            .notes
                            .iter()
                            .map(|note| string(note.clone()))
                            .collect(),
                    ),
                ),
            ],
        )
    } else {
        let mesh = match found.read(&bytes) {
            Some(Ok(mesh)) => mesh,
            Some(Err(refusal)) => return Err(image_error(from, refusal)),
            None => {
                return Err(TaskError::new(format!(
                    "{}: a {format} file describes surfaces rather than their shape",
                    from.display()
                )));
            }
        };
        (
            renew_mesh::blob::write(&mesh),
            vec![
                field("output", string("mesh-blob")),
                field("triangles", number(mesh.triangles())),
            ],
        )
    };
    write_file(out, &written)?;
    let text = format!(
        "read {} ({format}) into {} as {} ({} bytes)\n",
        from.display(),
        out.display(),
        if cooked {
            "a cooked model"
        } else {
            "a mesh blob"
        },
        written.len()
    );
    fields.splice(
        0..0,
        [
            field("from", string(from.display().to_string())),
            field("out", string(out.display().to_string())),
            field("format", string(format)),
            field("bytes", number(written.len())),
        ],
    );
    Ok(Outcome::ok(text, fields))
}

/// Every file under `root`, as `(name inside the pack, path)`, sorted.
fn pack_inputs(root: &Path) -> Result<Vec<(String, PathBuf)>, TaskError> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| TaskError::new(format!("cannot read {}: {error}", dir.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let joined = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if path.is_dir() {
                pending.push((path, joined));
            } else {
                found.push((joined, path));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// Pack every file under `from` into an indexed pack at `out`, entries
/// compressed with `codec` (`none`, `rle` or `lz4`) where that makes
/// them smaller. Returns the entry count.
///
/// # Errors
///
/// When `from` is not a directory, a file cannot be read, a name is
/// refused by the pack format, the codec is unknown, or `out` cannot be
/// written.
pub fn write_pack(from: &Path, out: &Path, codec: &str) -> Result<usize, TaskError> {
    if !from.is_dir() {
        return Err(TaskError::new(format!(
            "{} is not a directory",
            from.display()
        )));
    }
    let found = pack_inputs(from)?;
    let lz4 = super::Lz4Codec;
    let rle = renew_asset::RleCodec;
    let mut builder = renew_asset::IndexedPackBuilder::new();
    builder = match codec {
        "lz4" => builder.codec(&lz4),
        "rle" => builder.codec(&rle),
        "none" => builder,
        other => {
            return Err(TaskError::new(format!(
                "codec {other}: the codecs are none, rle and lz4"
            )));
        }
    };
    for (name, path) in &found {
        let bytes = read_capped(path, MAX_INPUT_BYTES)?;
        builder
            .insert_owned(name, bytes)
            .map_err(|error| TaskError::new(format!("{}: {error}", path.display())))?;
    }
    let count = builder.len();
    let bytes = builder
        .finish()
        .map_err(|error| TaskError::new(error.to_string()))?;
    write_file(out, &bytes)?;
    Ok(count)
}

/// [`write_pack`], reported.
///
/// # Errors
///
/// As [`write_pack`].
pub fn build_pack(from: &Path, out: &Path, codec: &str) -> Result<Outcome, TaskError> {
    let count = write_pack(from, out, codec)?;
    let size = std::fs::metadata(out).map_or(0, |meta| meta.len());
    Ok(Outcome::ok(
        format!(
            "packed {count} entries into {} ({size} bytes, codec {codec})\n",
            out.display()
        ),
        vec![
            field("out", string(out.display().to_string())),
            field("entries", number(count)),
            field("codec", string(codec)),
            field(
                "bytes",
                Value::Number(i64::try_from(size).unwrap_or(i64::MAX)),
            ),
        ],
    ))
}

fn is_font(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && matches!(
            &bytes[0..4],
            [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf"
        )
}
