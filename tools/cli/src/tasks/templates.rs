//! The project templates `renew new` instantiates, compiled into the
//! binary so the tool works away from the checkout it was built in.
//!
//! The sources ship in the CLI package's `templates/` directory.
//! Placeholders are `{{name}}` (the package name), `{{title}}`,
//! `{{template}}`, `{{engine:<path inside the engine>}}` (a dependency
//! source), and the documentation blocks filled in by [`render`].

use std::fmt::Write as _;

use super::project::{ENGINE_GIT, EngineSource};
use super::{Outcome, field, string};
use crate::json::Value;

/// One template.
#[derive(Clone, Copy, Debug)]
pub struct Template {
    /// What `--template` names it by.
    pub name: &'static str,
    /// One line on what it holds.
    pub summary: &'static str,
    /// Its own files: `(path in the project, contents)`.
    pub files: &'static [(&'static str, &'static str)],
    /// The template-specific section of `AGENTS.md`.
    pub notes: &'static str,
}

/// Every template, in the order `renew templates` lists them.
pub const ALL: [Template; 4] = [
    Template {
        name: "3d",
        summary: "a lit 3D scene with fixed-point rigid-body physics, keyboard control, \
                  post-processing and a canvas overlay",
        files: &[
            (
                "Cargo.toml",
                include_str!("../../templates/3d/Cargo.toml.in"),
            ),
            (
                "src/main.rs",
                include_str!("../../templates/3d/src/main.rs"),
            ),
        ],
        notes: include_str!("../../templates/3d/notes.md"),
    },
    Template {
        name: "2d",
        summary: "a 2D sprite game with fixed-point collision (renew-physics2d) and a seeded \
                  generator",
        files: &[
            (
                "Cargo.toml",
                include_str!("../../templates/2d/Cargo.toml.in"),
            ),
            (
                "src/main.rs",
                include_str!("../../templates/2d/src/main.rs"),
            ),
        ],
        notes: include_str!("../../templates/2d/notes.md"),
    },
    Template {
        name: "ui",
        summary: "an interface (panel, labels, buttons) from the UI toolkit over a rendered 3D \
                  scene",
        files: &[
            (
                "Cargo.toml",
                include_str!("../../templates/ui/Cargo.toml.in"),
            ),
            (
                "src/main.rs",
                include_str!("../../templates/ui/src/main.rs"),
            ),
        ],
        notes: include_str!("../../templates/ui/notes.md"),
    },
    Template {
        name: "headless",
        summary: "a deterministic fixed-point simulation that reports a digest; GPU code only \
                  behind a feature",
        files: &[
            (
                "Cargo.toml",
                include_str!("../../templates/headless/Cargo.toml.in"),
            ),
            (
                "src/main.rs",
                include_str!("../../templates/headless/src/main.rs"),
            ),
        ],
        notes: include_str!("../../templates/headless/notes.md"),
    },
];

/// The guide for assistants, shared by every template.
pub const AGENTS: &str = include_str!("../../templates/common/AGENTS.md");
/// The project README, shared by every template.
pub const README: &str = include_str!("../../templates/common/README.md");
/// The project's `.gitignore`.
pub const GITIGNORE: &str = include_str!("../../templates/common/gitignore");
/// The getting-started guide.
pub const GETTING_STARTED: &str = include_str!("../../templates/GETTING-STARTED.md");

/// The template called `name`.
#[must_use]
pub fn find(name: &str) -> Option<&'static Template> {
    ALL.iter().find(|template| template.name == name)
}

/// Every template's name.
#[must_use]
pub fn names() -> Vec<&'static str> {
    ALL.iter().map(|template| template.name).collect()
}

/// `renew templates`.
#[must_use]
pub fn list() -> Outcome {
    let mut text = String::new();
    for template in &ALL {
        let _ = writeln!(text, "{:<9} {}", template.name, template.summary);
    }
    let items = ALL
        .iter()
        .map(|template| {
            Value::Object(vec![
                field("name", string(template.name)),
                field("summary", string(template.summary)),
            ])
        })
        .collect();
    Outcome::ok(text, vec![field("templates", Value::Array(items))])
}

/// `my-game` -> `My Game`.
#[must_use]
pub fn title_of(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A JSON string literal.
fn json_text(text: &str) -> String {
    format!("\"{}\"", crate::json::escaped(text))
}

/// The `.mcp.json` a project gets.
#[must_use]
pub fn mcp_json(engine: &EngineSource) -> String {
    let mut arguments = vec![json_text("--root"), json_text(".")];
    if let EngineSource::Path(root) = engine {
        arguments.push(json_text("--engine"));
        arguments.push(json_text(&root.display().to_string().replace('\\', "/")));
    }
    format!(
        "{{\n  \"mcpServers\": {{\n    \"renew\": {{\n      \"command\": \"renew-mcp\",\n      \"args\": [{}]\n    }}\n  }}\n}}\n",
        arguments.join(", ")
    )
}

/// Every file of a new project: `(path, contents)`.
#[must_use]
pub fn render(
    template: &Template,
    name: &str,
    engine: &EngineSource,
) -> Vec<(&'static str, String)> {
    let title = title_of(name);
    let (engine_docs, engine_source, install, engine_arg) = match engine {
        EngineSource::Path(root) => {
            let root_text = root.display().to_string().replace('\\', "/");
            (
                format!(
                    "The engine checkout is at `{root_text}`. Look up each crate in `crates/<crate>/` or \
                     `crates/core/<crate>/` for the five core libraries. \
                     `renew doc` lists the crates; `renew doc <crate>` prints one crate's README \
                     and API summary; `renew doc --search \"<terms>\"` searches them. \
                     `cargo doc --open` builds the API reference of every crate this project \
                     uses. The getting-started guide is \
                     `{root_text}/tools/cli/templates/GETTING-STARTED.md` (in the v0.3.0 release checkout, `{root_text}/templates/GETTING-STARTED.md`)."
                ),
                format!("path dependencies on the checkout at `{root_text}`"),
                format!("cargo install --path {root_text}/tools/mcp"),
                format!(" --engine {root_text}"),
            )
        }
        EngineSource::Git(rev) => (
            format!(
                "The engine is {ENGINE_GIT} at `{rev}`. `cargo doc --open` builds the API \
                 reference of every engine crate this project uses. \
                 With an engine checkout, `renew doc <crate>` prints one crate's \
                 README and API summary and `renew doc --search \"<terms>\"` searches them."
            ),
            format!("{ENGINE_GIT} at `{rev}`"),
            format!(
                "cargo install --git {ENGINE_GIT} {} {rev} renew-mcp",
                if rev.len() >= 7 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
                    "--rev"
                } else {
                    "--tag"
                }
            ),
            String::new(),
        ),
    };
    let mcp = mcp_json(engine);
    let fill = |text: &str| -> String {
        let mut out = text
            .replace("{{name}}", name)
            .replace("{{title}}", &title)
            .replace("{{template}}", template.name)
            .replace("{{engine_docs}}", &engine_docs)
            .replace("{{engine_source}}", &engine_source)
            .replace("{{mcp_install}}", &install)
            .replace("{{mcp_engine_arg}}", &engine_arg)
            .replace("{{mcp_json}}", mcp.trim_end())
            .replace("{{template_notes}}", template.notes.trim_end());
        // Dependency sources: `{{engine:crates/app}}`.
        while let Some(start) = out.find("{{engine:") {
            let Some(length) = out[start..].find("}}") else {
                break;
            };
            let relative = out[start + "{{engine:".len()..start + length].to_string();
            out.replace_range(start..start + length + 2, &engine.dependency(&relative));
        }
        out
    };
    let agents = fill(AGENTS);
    let mut files: Vec<(&'static str, String)> = template
        .files
        .iter()
        .map(|(path, contents)| (*path, fill(contents)))
        .collect();
    files.push(("AGENTS.md", agents.clone()));
    files.push(("CLAUDE.md", agents));
    files.push(("README.md", fill(README)));
    files.push((".mcp.json", mcp));
    files.push((".gitignore", GITIGNORE.to_string()));
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn every_placeholder_is_filled() {
        for template in &ALL {
            for engine in [
                EngineSource::Path(PathBuf::from("C:/engine")),
                EngineSource::Git("v1.0.0".to_string()),
            ] {
                for (path, contents) in render(template, "my-game", &engine) {
                    assert!(
                        !contents.contains("{{"),
                        "{} {path} keeps a placeholder: {}",
                        template.name,
                        contents
                            .lines()
                            .find(|line| line.contains("{{"))
                            .unwrap_or_default()
                    );
                }
            }
        }
    }

    #[test]
    fn the_assistant_guides_are_identical() {
        let files = render(&ALL[0], "g", &EngineSource::Git("v1".to_string()));
        let agents = files.iter().find(|(path, _)| *path == "AGENTS.md");
        let claude = files.iter().find(|(path, _)| *path == "CLAUDE.md");
        assert_eq!(agents.map(|f| &f.1), claude.map(|f| &f.1));
    }

    #[test]
    fn the_server_registration_is_valid_json() {
        let text = mcp_json(&EngineSource::Path(PathBuf::from("C:\\a \"b\"\\renew")));
        let parsed = crate::json::parse(&text).expect("valid JSON");
        assert!(
            parsed
                .get("mcpServers")
                .and_then(|s| s.get("renew"))
                .is_some()
        );
    }

    #[test]
    fn local_projects_link_to_the_packaged_getting_started_guide() {
        let engine = EngineSource::Path(PathBuf::from("C:/engine"));
        let files = render(&ALL[0], "my-game", &engine);
        let guide = files.iter().find(|(path, _)| *path == "AGENTS.md");
        let (_, text) = guide.expect("generated project has an assistant guide");
        assert!(text.contains("C:/engine/tools/cli/templates/GETTING-STARTED.md"));
        assert!(GETTING_STARTED.contains("renew new"));
    }

    #[test]
    fn titles_read_as_words() {
        assert_eq!(title_of("my-game"), "My Game");
        assert_eq!(title_of("space_rocks2"), "Space Rocks2");
    }
}
