//! The glTF sample models the model scenes show. They are not part of
//! the repository: `fetch-assets.sh` (or `fetch-assets.ps1`) downloads a
//! pinned list into `samples/showcase/assets/` and checks every file's
//! SHA-256. A run looks there unless `--assets DIR` names another
//! folder. The files are read only through the engine's importer, which
//! treats them as untrusted bytes.

use std::path::{Path, PathBuf};

use renew_app::{AppError, Context};
use renew_mesh::Normals;
use renew_mesh::import::{self, ImportOptions};
use renew_mesh::scene::Scene;

/// The folder the fetch scripts fill.
pub(crate) fn root(ctx: &Context) -> PathBuf {
    ctx.arg_value("--assets").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("assets"),
        PathBuf::from,
    )
}

/// Imports sample model `name` from `root`: the binary form
/// (`<name>/glTF-Binary/<name>.glb`) when it was fetched, else the
/// plain form with its buffers and images beside it.
pub(crate) fn load(root: &Path, name: &str) -> Result<Scene, AppError> {
    let options = ImportOptions {
        normals: Normals::Smooth,
        ..ImportOptions::default()
    };
    let binary = root
        .join(name)
        .join("glTF-Binary")
        .join(format!("{name}.glb"));
    let text = root.join(name).join("glTF").join(format!("{name}.gltf"));
    let missing = || {
        AppError::msg(format!(
            "sample model {name} is not in {}: run samples/showcase/fetch-assets.sh (or .ps1) first",
            root.display()
        ))
    };
    if binary.is_file() {
        let bytes = read(&binary)?;
        return import::gltf(&bytes, &options)
            .map_err(|error| AppError::game(format!("importing {}", binary.display()), error));
    }
    if !text.is_file() {
        return Err(missing());
    }
    let bytes = read(&text)?;
    let folder = text.parent().map(Path::to_path_buf).ok_or_else(missing)?;
    import::gltf_with(&bytes, &options, &mut |file: &str| {
        std::fs::read(folder.join(file)).ok()
    })
    .map_err(|error| AppError::game(format!("importing {}", text.display()), error))
}

fn read(path: &Path) -> Result<Vec<u8>, AppError> {
    std::fs::read(path).map_err(|error| AppError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}
