//! `renew navmesh-bake`: a navigation mesh voxel-baked from a model's
//! triangles, written as OBJ polygons a modelling tool can open beside the
//! level.
//!
//! The model is read with the engine's importer and flattened into world
//! space (every placed mesh, every node's transform applied); its
//! triangles go to `renew_nav::bake_polygons`, the same baker
//! `NavMesh::bake` runs, with the agent and voxel sizes from the flags.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use renew_fixed::{Angle, Fixed, Vec3};

use super::{
    Context, MAX_INPUT_BYTES, Outcome, TaskError, field, number, read_capped, string, write_file,
};
use crate::cli::Options;
use crate::json::Value;

/// A positive length flag in metres, as fixed-point.
fn metres(options: &Options, flag: &str, default: Fixed) -> Result<Fixed, TaskError> {
    let Some(text) = options.value(flag) else {
        return Ok(default);
    };
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| TaskError::new(format!("{flag} {text}: not a number")))?;
    if !(value.is_finite() && value > 0.0 && value <= 1000.0) {
        return Err(TaskError::new(format!(
            "{flag} {text}: a length in metres above 0 and at most 1000"
        )));
    }
    // Whole 1/65536ths of a metre, the fixed-point type's own resolution:
    // the conversion is exact for every value that range allows.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "at most 1000 * 65536, far inside i64"
    )]
    let ticks = (value * 65536.0).round() as i64;
    Ok(Fixed::from_bits(ticks.max(1)))
}

/// `renew navmesh-bake`.
#[expect(
    clippy::too_many_lines,
    reason = "flags, import, bake, OBJ and report, in order"
)]
///
/// # Errors
///
/// When the model cannot be read, a flag value is malformed, the baker
/// refuses the geometry, or the output cannot be written.
pub fn bake(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let from = context.path(options.value("--from").unwrap_or_default());
    let out = context.path(options.value("--out").unwrap_or_default());
    let mut config = renew_nav::BakeConfig {
        cell_size: metres(options, "--cell-size", Fixed::from_ratio(1, 4))?,
        cell_height: metres(options, "--cell-height", Fixed::from_ratio(1, 8))?,
        agent_radius: metres(options, "--agent-radius", Fixed::from_ratio(2, 5))?,
        agent_height: metres(options, "--agent-height", Fixed::from_int(2))?,
        max_climb: metres(options, "--max-climb", Fixed::from_ratio(2, 5))?,
        ..renew_nav::BakeConfig::default()
    };
    if let Some(text) = options.value("--max-slope") {
        let degrees: i32 = text
            .trim()
            .parse()
            .map_err(|_| TaskError::new(format!("--max-slope {text}: whole degrees, 0 to 89")))?;
        if !(0..=89).contains(&degrees) {
            return Err(TaskError::new("--max-slope: whole degrees, 0 to 89"));
        }
        config.max_slope = Angle::from_degrees(degrees);
    }

    let bytes = read_capped(&from, MAX_INPUT_BYTES)?;
    let folder = from.parent().map_or_else(
        || std::path::PathBuf::from("."),
        std::path::Path::to_path_buf,
    );
    let mut resolver = |name: &str| -> Option<Vec<u8>> {
        let inside = renew_mesh::import::inside(name)?;
        std::fs::read(folder.join(inside)).ok()
    };
    let import_options = renew_mesh::import::ImportOptions {
        keep_images: false,
        ..renew_mesh::import::ImportOptions::default()
    };
    let scene = renew_mesh::import::model(&bytes, &import_options, &mut resolver)
        .map_err(|error| TaskError::new(format!("{}: {error}", from.display())))?;
    drop(bytes);
    let mesh = scene
        .try_flatten(1 << 30)
        .map_err(|error| TaskError::new(format!("{}: {error}", from.display())))?;
    let vertices: Vec<Vec3> = mesh.positions.iter().map(|p| Vec3::from_f32(*p)).collect();
    let indices = mesh.indices.clone();
    if indices.len() < 3 {
        return Err(TaskError::new(format!(
            "{} holds no triangles",
            from.display()
        )));
    }
    let polygons = renew_nav::bake_polygons(&vertices, &indices, &config).map_err(|error| {
        TaskError::new(format!("{}: the baker refused it: {error}", from.display()))
    })?;

    // OBJ, with vertices shared between polygons by exact position.
    let mut index_of: BTreeMap<(i64, i64, i64), usize> = BTreeMap::new();
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut faces: Vec<Vec<usize>> = Vec::with_capacity(polygons.len());
    let mut area = 0.0_f64;
    let mut low = [f32::MAX; 3];
    let mut high = [f32::MIN; 3];
    for polygon in &polygons {
        let mut face = Vec::with_capacity(polygon.len());
        for point in polygon {
            let key = (point.x.to_bits(), point.y.to_bits(), point.z.to_bits());
            let next = positions.len();
            let index = *index_of.entry(key).or_insert(next);
            if index == next {
                let p = point.to_f32();
                for axis in 0..3 {
                    low[axis] = low[axis].min(p[axis]);
                    high[axis] = high[axis].max(p[axis]);
                }
                positions.push(p);
            }
            face.push(index + 1);
        }
        // Shoelace over the ground plane.
        let mut twice = 0.0_f64;
        for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
            let (a, b) = (a.to_f32(), b.to_f32());
            twice += f64::from(a[0]) * f64::from(b[2]) - f64::from(b[0]) * f64::from(a[2]);
        }
        area += twice.abs() / 2.0;
        faces.push(face);
    }
    let mut obj = format!(
        "# navigation mesh baked from {}\n# {} polygons, {} vertices; +Y up, metres\n",
        from.file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        faces.len(),
        positions.len()
    );
    for p in &positions {
        let _ = writeln!(obj, "v {} {} {}", p[0], p[1], p[2]);
    }
    for face in &faces {
        obj.push('f');
        for index in face {
            let _ = write!(obj, " {index}");
        }
        obj.push('\n');
    }
    write_file(&out, obj.as_bytes())?;

    let bounds = if positions.is_empty() {
        Value::Null
    } else {
        let triple =
            |v: [f32; 3]| Value::Array(v.iter().map(|c| Value::Float(f64::from(*c))).collect());
        Value::Object(vec![field("min", triple(low)), field("max", triple(high))])
    };
    let text = format!(
        "baked {} polygons ({} vertices, {area:.1} square metres walkable) from {} triangles of {} into {}\n",
        faces.len(),
        positions.len(),
        indices.len() / 3,
        from.display(),
        out.display()
    );
    Ok(Outcome::ok(
        text,
        vec![
            field("from", string(from.display().to_string())),
            field("out", string(out.display().to_string())),
            field("triangles", number(indices.len() / 3)),
            field("polygons", number(faces.len())),
            field("vertices", number(positions.len())),
            field("walkable_area", Value::Float(area)),
            field("bounds", bounds),
        ],
    ))
}
