//! Offline engine documentation: the crate list, one crate's README and
//! API summary, and a search over all of them.
//!
//! Everything is read from the engine checkout's files: each crate's
//! manifest (`[package.metadata.renew]` purpose and maturity), its
//! `README.md`, and the `pub` items declared in its `src/` tree with the
//! first line of their doc comments. The summary lists items as they are
//! declared; an item inside a private module is listed too, marked by its
//! file, so read the README for what the crate exports by name.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{Context, Outcome, TaskError, field, number, project, string};
use crate::cli::Options;
use crate::json::Value;

/// The most API lines one summary holds.
const MAX_API_LINES: usize = 1500;
/// The most search hits returned.
const MAX_HITS: usize = 60;

/// One engine crate, as its manifest describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrateInfo {
    /// The package name (`renew-app`).
    pub name: String,
    /// Its directory.
    pub dir: PathBuf,
    /// `description` from `[package]`.
    pub description: String,
    /// `purpose` from `[package.metadata.renew]`.
    pub purpose: String,
    /// `maturity` from `[package.metadata.renew]`.
    pub maturity: String,
    /// `simulation = true`: the crate is held to the determinism rules.
    pub simulation: bool,
    /// Its cargo features.
    pub features: Vec<String>,
}

impl CrateInfo {
    /// The crate as a JSON object.
    #[must_use]
    pub fn to_json(&self) -> Value {
        Value::Object(vec![
            field("name", string(&self.name)),
            field("description", string(&self.description)),
            field("purpose", string(&self.purpose)),
            field("maturity", string(&self.maturity)),
            field("simulation", Value::Bool(self.simulation)),
            field(
                "features",
                Value::Array(self.features.iter().map(string).collect()),
            ),
        ])
    }
}

/// A TOML string value (`key = "value"`), or `None`.
fn toml_string(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start();
    let value = rest.strip_prefix('=')?.trim();
    let value = value.strip_prefix('"')?;
    let end = value.rfind('"')?;
    Some(value[..end].replace("\\\"", "\""))
}

/// Read one crate manifest. `None` when it declares no package.
#[must_use]
pub fn read_manifest(dir: &Path) -> Option<CrateInfo> {
    let text = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let mut info = CrateInfo {
        dir: dir.to_path_buf(),
        ..CrateInfo::default()
    };
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            section = line.to_string();
            continue;
        }
        match section.as_str() {
            "[package]" => {
                if let Some(value) = toml_string(line, "name") {
                    info.name = value;
                } else if let Some(value) = toml_string(line, "description") {
                    info.description = value;
                }
            }
            "[package.metadata.renew]" => {
                if let Some(value) = toml_string(line, "purpose") {
                    info.purpose = value;
                } else if let Some(value) = toml_string(line, "maturity") {
                    info.maturity = value;
                } else if line.starts_with("simulation") {
                    info.simulation = line.contains("true");
                }
            }
            "[features]" => {
                if let Some((key, _)) = line.split_once('=')
                    && !line.starts_with('#')
                {
                    let key = key.trim();
                    if !key.is_empty() && key != "default" {
                        info.features.push(key.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    (!info.name.is_empty()).then_some(info)
}

/// Every crate under the engine's `crates/` directory, by name.
///
/// # Errors
///
/// When the directory cannot be read.
pub fn crates(engine: &Path) -> Result<Vec<CrateInfo>, TaskError> {
    let mut found = Vec::new();
    let mut pending = vec![engine.join("crates")];
    while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|error| TaskError::new(format!("cannot read {}: {error}", dir.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(info) = read_manifest(&path) {
                found.push(info);
            } else if path.parent() == Some(&engine.join("crates")) {
                // `crates/core/*` nests one level deeper.
                pending.push(path);
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// The crate called `name` (with or without the `renew-` prefix).
///
/// # Errors
///
/// When there is no such crate.
pub fn find_crate(engine: &Path, name: &str) -> Result<CrateInfo, TaskError> {
    let wanted = if name.starts_with("renew-") || name.starts_with("renew_") {
        name.replace('_', "-")
    } else {
        format!("renew-{}", name.replace('_', "-"))
    };
    let all = crates(engine)?;
    all.iter()
        .find(|info| info.name == wanted)
        .cloned()
        .ok_or_else(|| {
            TaskError::new(format!(
                "no engine crate `{name}`; the crates are {}",
                all.iter()
                    .map(|info| info.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// The crate's README, or a note that it has none.
#[must_use]
pub fn readme(info: &CrateInfo) -> String {
    std::fs::read_to_string(info.dir.join("README.md"))
        .unwrap_or_else(|_| format!("{} has no README.md.\n", info.name))
}

/// The crate's `pub` declarations, one per line, with the first line of
/// each one's doc comment, grouped by file.
#[must_use]
pub fn api_summary(info: &CrateInfo) -> String {
    let mut files = Vec::new();
    collect_rs(&info.dir.join("src"), &mut files);
    files.sort();
    let mut out = format!("# {} API summary\n\n", info.name);
    let mut lines = 0;
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let relative = file
            .strip_prefix(&info.dir)
            .unwrap_or(&file)
            .display()
            .to_string()
            .replace('\\', "/");
        let mut doc = String::new();
        let mut items = Vec::new();
        let mut in_tests = false;
        for raw in text.lines() {
            let line = raw.trim();
            if line.starts_with("#[cfg(test)]") {
                in_tests = true;
            }
            if in_tests {
                continue;
            }
            if let Some(comment) = line.strip_prefix("///") {
                if doc.is_empty() {
                    doc = comment.trim().to_string();
                }
                continue;
            }
            if line.starts_with("#[") || line.is_empty() {
                if line.is_empty() {
                    doc.clear();
                }
                continue;
            }
            let declares = [
                "pub fn ",
                "pub const fn ",
                "pub struct ",
                "pub enum ",
                "pub trait ",
                "pub type ",
                "pub const ",
                "pub static ",
                "pub mod ",
                "pub use ",
                "pub unsafe fn ",
                "pub async fn ",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix));
            if declares {
                let signature = line
                    .trim_end_matches('{')
                    .trim_end_matches(';')
                    .trim_end()
                    .to_string();
                if doc.is_empty() {
                    items.push(format!("- `{signature}`"));
                } else {
                    items.push(format!("- `{signature}` — {doc}"));
                }
            }
            doc.clear();
        }
        if items.is_empty() {
            continue;
        }
        let _ = writeln!(out, "## {relative}\n");
        for item in items {
            if lines >= MAX_API_LINES {
                let _ = writeln!(out, "\n(cut at {MAX_API_LINES} items)");
                return out;
            }
            let _ = writeln!(out, "{item}");
            lines += 1;
        }
        out.push('\n');
    }
    out
}

fn collect_rs(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The crate it is in.
    pub krate: String,
    /// `readme` or `api`.
    pub source: &'static str,
    /// The matching line.
    pub line: String,
    /// The heading (README) or file (API) above it.
    pub section: String,
}

/// Lines of every crate's README and API summary that contain every term
/// (case-insensitive), README hits first.
///
/// # Errors
///
/// When the crate list cannot be read.
pub fn search(engine: &Path, terms: &str) -> Result<Vec<Hit>, TaskError> {
    let terms: Vec<String> = terms.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Err(TaskError::new("--search needs at least one term"));
    }
    let mut readme_hits = Vec::new();
    let mut api_hits = Vec::new();
    for info in crates(engine)? {
        for (source, text) in [("readme", readme(&info)), ("api", api_summary(&info))] {
            let mut section = String::new();
            for line in text.lines() {
                if line.starts_with('#') {
                    section = line.trim_start_matches('#').trim().to_string();
                }
                let lower = line.to_lowercase();
                let name_lower = info.name.to_lowercase();
                if terms
                    .iter()
                    .all(|term| lower.contains(term.as_str()) || name_lower.contains(term.as_str()))
                    && terms.iter().any(|term| lower.contains(term.as_str()))
                {
                    let hit = Hit {
                        krate: info.name.clone(),
                        source,
                        line: line.trim().chars().take(400).collect(),
                        section: section.clone(),
                    };
                    if source == "readme" {
                        readme_hits.push(hit);
                    } else {
                        api_hits.push(hit);
                    }
                }
            }
        }
    }
    readme_hits.extend(api_hits);
    readme_hits.truncate(MAX_HITS);
    Ok(readme_hits)
}

fn engine(context: &Context) -> Result<PathBuf, TaskError> {
    project::engine_root(context).ok_or_else(|| {
        TaskError::new(
            "no engine checkout was found (looked here, above here, beside here, and where this \
             tool was built)",
        )
    })
}

/// `renew doc`.
///
/// # Errors
///
/// When no engine checkout is found, or the named crate does not exist.
pub fn doc(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let engine = engine(context)?;
    if let Some(terms) = options.value("--search") {
        if options.positional.is_some() {
            return Err(TaskError::new("name a crate or pass --search, not both"));
        }
        let hits = search(&engine, terms)?;
        let mut text = String::new();
        for hit in &hits {
            let _ = writeln!(
                text,
                "{} [{}: {}] {}",
                hit.krate, hit.source, hit.section, hit.line
            );
        }
        let _ = writeln!(text, "{} matches", hits.len());
        let items = hits
            .iter()
            .map(|hit| {
                Value::Object(vec![
                    field("crate", string(&hit.krate)),
                    field("source", string(hit.source)),
                    field("section", string(&hit.section)),
                    field("line", string(&hit.line)),
                ])
            })
            .collect();
        return Ok(Outcome::ok(
            text,
            vec![
                field("query", string(terms)),
                field("hits", Value::Array(items)),
            ],
        ));
    }
    match options.positional.as_deref() {
        None => {
            let all = crates(&engine)?;
            let mut text = String::new();
            for info in &all {
                let _ = writeln!(
                    text,
                    "{:<18} {:<9} {}{}",
                    info.name,
                    info.maturity,
                    if info.purpose.is_empty() {
                        &info.description
                    } else {
                        &info.purpose
                    },
                    if info.simulation { " [simulation]" } else { "" }
                );
            }
            Ok(Outcome::ok(
                text,
                vec![
                    field("engine", string(engine.display().to_string())),
                    field("count", number(all.len())),
                    field(
                        "crates",
                        Value::Array(all.iter().map(CrateInfo::to_json).collect()),
                    ),
                ],
            ))
        }
        Some(name) => {
            let info = find_crate(&engine, name)?;
            let readme = readme(&info);
            let api = api_summary(&info);
            let text = format!("{readme}\n\n{api}");
            Ok(Outcome::ok(
                text,
                vec![
                    field("crate", info.to_json()),
                    field("readme", string(readme)),
                    field("api", string(api)),
                ],
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_reads_its_metadata() {
        let dir = std::env::temp_dir().join(format!("renew-doc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"renew-x\"\ndescription = \"An x\"\n\n[package.metadata.renew]\n\
             purpose = \"Does x.\"\nmaturity = \"bootstrap\"\nsimulation = true\n\n[features]\n\
             default = [\"a\"]\na = []\nb = [\"a\"]\n",
        )
        .expect("write");
        let info = read_manifest(&dir).expect("a package");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(info.name, "renew-x");
        assert_eq!(info.purpose, "Does x.");
        assert_eq!(info.maturity, "bootstrap");
        assert!(info.simulation);
        assert_eq!(info.features, ["a", "b"]);
    }
}
