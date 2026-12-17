//! Resources (the getting-started guide, each crate's README and API
//! summary, the templates' files) and prompts (a few task starters).

use std::path::Path;

/// What a resource's text is, by its file name.
fn mime_of(path: &str) -> &'static str {
    if Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
    {
        "text/x-rust"
    } else {
        "text/plain"
    }
}

/// A prompt's arguments, looked up by name.
type Lookup<'a> = dyn Fn(&str) -> Option<String> + 'a;

use renew_cli::tasks::{docs, templates};
use renew_json::tree::Tree;

use crate::wire::{object, text};

/// The guide's address.
pub const GUIDE_URI: &str = "renew://guide/getting-started";

/// One listed resource.
pub struct Resource {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime: &'static str,
}

impl Resource {
    /// As `resources/list` returns it.
    #[must_use]
    pub fn definition(&self) -> Tree {
        object(vec![
            ("uri", text(&self.uri)),
            ("name", text(&self.name)),
            ("description", text(&self.description)),
            ("mimeType", text(self.mime)),
        ])
    }
}

/// Every resource, given the engine checkout (crate resources need one).
#[must_use]
pub fn resources(engine: Option<&Path>) -> Vec<Resource> {
    let mut list = vec![Resource {
        uri: GUIDE_URI.to_string(),
        name: "getting-started".to_string(),
        description: "How to create, run, test and capture a renew game project".to_string(),
        mime: "text/markdown",
    }];
    for template in &templates::ALL {
        for (path, _) in template.files {
            list.push(Resource {
                uri: format!("renew://template/{}/{path}", template.name),
                name: format!("template {} {path}", template.name),
                description: format!(
                    "The `{}` template's {path}, before its placeholders are filled",
                    template.name
                ),
                mime: mime_of(path),
            });
        }
        list.push(Resource {
            uri: format!("renew://template/{}/AGENTS.md", template.name),
            name: format!("template {} AGENTS.md", template.name),
            description: format!(
                "The coding-assistant notes a `{}` project starts with",
                template.name
            ),
            mime: "text/markdown",
        });
    }
    if let Some(engine) = engine
        && let Ok(crates) = docs::crates(engine)
    {
        for info in crates {
            let short = info.name.trim_start_matches("renew-").to_string();
            let purpose = if info.purpose.is_empty() {
                info.description.clone()
            } else {
                info.purpose.clone()
            };
            list.push(Resource {
                uri: format!("renew://crate/{short}/readme"),
                name: format!("{} README", info.name),
                description: purpose.clone(),
                mime: "text/markdown",
            });
            list.push(Resource {
                uri: format!("renew://crate/{short}/api"),
                name: format!("{} API summary", info.name),
                description: format!("Public declarations of {}", info.name),
                mime: "text/markdown",
            });
        }
    }
    list
}

/// The URI templates `resources/templates/list` returns.
#[must_use]
pub fn resource_templates() -> Vec<Tree> {
    vec![
        object(vec![
            ("uriTemplate", text("renew://crate/{crate}/readme")),
            ("name", text("crate README")),
            (
                "description",
                text("An engine crate's README; {crate} without the renew- prefix"),
            ),
            ("mimeType", text("text/markdown")),
        ]),
        object(vec![
            ("uriTemplate", text("renew://crate/{crate}/api")),
            ("name", text("crate API summary")),
            (
                "description",
                text("An engine crate's public declarations with their first doc line"),
            ),
            ("mimeType", text("text/markdown")),
        ]),
    ]
}

/// The contents behind `uri`: `(mime type, text)`, or `None` when there
/// is no such resource.
#[must_use]
pub fn read(uri: &str, engine: Option<&Path>) -> Option<(&'static str, String)> {
    if uri == GUIDE_URI {
        return Some(("text/markdown", templates::GETTING_STARTED.to_string()));
    }
    if let Some(rest) = uri.strip_prefix("renew://template/") {
        let (name, file) = rest.split_once('/')?;
        let template = templates::find(name)?;
        if file == "AGENTS.md" {
            let notes = templates::AGENTS.replace("{{template_notes}}", template.notes.trim_end());
            return Some(("text/markdown", notes));
        }
        let (path, contents) = template.files.iter().find(|(path, _)| *path == file)?;
        let mime = mime_of(path);
        return Some((mime, (*contents).to_string()));
    }
    if let Some(rest) = uri.strip_prefix("renew://crate/") {
        let (name, part) = rest.split_once('/')?;
        let info = docs::find_crate(engine?, name).ok()?;
        return match part {
            "readme" => Some(("text/markdown", docs::readme(&info))),
            "api" => Some(("text/markdown", docs::api_summary(&info))),
            _ => None,
        };
    }
    None
}

/// One prompt argument.
struct Argument {
    name: &'static str,
    description: &'static str,
    required: bool,
}

/// One prompt.
pub struct Prompt {
    pub name: &'static str,
    title: &'static str,
    description: &'static str,
    arguments: &'static [Argument],
    body: fn(&Lookup<'_>) -> String,
}

impl Prompt {
    /// As `prompts/list` returns it.
    #[must_use]
    pub fn definition(&self) -> Tree {
        object(vec![
            ("name", text(self.name)),
            ("title", text(self.title)),
            ("description", text(self.description)),
            (
                "arguments",
                Tree::Array(
                    self.arguments
                        .iter()
                        .map(|argument| {
                            object(vec![
                                ("name", text(argument.name)),
                                ("description", text(argument.description)),
                                ("required", Tree::Bool(argument.required)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }

    /// The required arguments `given` lacks.
    #[must_use]
    pub fn missing(&self, given: &Lookup<'_>) -> Vec<&'static str> {
        self.arguments
            .iter()
            .filter(|argument| argument.required && given(argument.name).is_none())
            .map(|argument| argument.name)
            .collect()
    }

    /// The prompt's text with `given` filled in.
    #[must_use]
    pub fn render(&self, given: &Lookup<'_>) -> String {
        (self.body)(given)
    }

    /// One line on what it is for.
    #[must_use]
    pub const fn description(&self) -> &'static str {
        self.description
    }
}

fn start_3d(given: &Lookup<'_>) -> String {
    let name = given("name").unwrap_or_else(|| "my-game".to_string());
    let idea = given("idea").map_or_else(String::new, |idea| format!(" The game: {idea}."));
    format!(
        "Start a 3D game called `{name}` on the renew engine.{idea}\n\n\
         1. Create it with the create_project tool (name `{name}`, template `3d`).\n\
         2. Read its AGENTS.md for the commands and conventions.\n\
         3. Build it with build_project and fix any errors.\n\
         4. Run it with run_headless and note the digest.\n\
         5. Take a picture with capture_screenshot and look at it.\n\
         6. Then change src/main.rs toward the game described above, checking each step with \
         build_project, test_project and capture_screenshot."
    )
}

fn add_physics(given: &Lookup<'_>) -> String {
    let kind = given("dimensions").unwrap_or_else(|| "3d".to_string());
    let what =
        given("objects").map_or_else(String::new, |objects| format!(" The objects: {objects}."));
    let crate_text = if kind == "2d" {
        "renew-physics2d (fixed-point shapes; `collide`, `sweep`, ray `cast`; a collider world built on renew-ecs entities)"
    } else {
        "renew-rigid (a fixed-point rigid-body world: bodies, colliders, joints, ray and shape queries; `World::step(dt)` once per tick, `World::digest()`)"
    };
    format!(
        "Add {kind} physics to the scene in this renew project.{what}\n\n\
         The engine crate for it is {crate_text}. Read its README with the crate_api tool first. \
         Step the physics only in `Game::fixed_update`, with `dt` = 1 / tick rate as a \
         `renew_fixed::Fixed`; fold its digest into `Game::digest`; draw bodies from their poses \
         in `render`, converting with the `to_f32` helpers. Check the result with build_project, \
         test_project, determinism_check and capture_screenshot."
    )
}

fn add_hud(given: &Lookup<'_>) -> String {
    let content = given("content").unwrap_or_else(|| "a score and a health bar".to_string());
    format!(
        "Add a heads-up display to this renew project showing {content}.\n\n\
         Two engine options: the canvas plugin (`renew_app::plugins::CanvasPlugin`, feature \
         `canvas`; draw shapes and text on the `CanvasLayer` resource each frame in `render`) or \
         the UI plugin (`UiPlugin`, feature `ui`; build widgets once on the `UiLayer` resource and \
         update their text in `update`). Read the renew-canvas or renew-ui README with crate_api \
         to choose. The HUD reads game state but never changes it. Check it with build_project and \
         capture_screenshot."
    )
}

/// Every prompt.
#[must_use]
pub fn prompts() -> Vec<Prompt> {
    vec![
        Prompt {
            name: "start_3d_game",
            title: "Start a 3D game",
            description: "Create a 3D renew project, build it, run it headless, capture a screenshot, then work toward a described game",
            arguments: &[
                Argument {
                    name: "name",
                    description: "The project's name (letters, digits, - and _)",
                    required: true,
                },
                Argument {
                    name: "idea",
                    description: "A sentence about the game to build",
                    required: false,
                },
            ],
            body: start_3d,
        },
        Prompt {
            name: "add_physics",
            title: "Add physics to my scene",
            description: "Add deterministic rigid-body (3D) or collision (2D) physics to the current project",
            arguments: &[
                Argument {
                    name: "dimensions",
                    description: "3d (default) or 2d",
                    required: false,
                },
                Argument {
                    name: "objects",
                    description: "What should be simulated",
                    required: false,
                },
            ],
            body: add_physics,
        },
        Prompt {
            name: "add_hud",
            title: "Add a HUD",
            description: "Add a heads-up display drawn with the canvas or UI plugin",
            arguments: &[Argument {
                name: "content",
                description: "What the HUD shows",
                required: false,
            }],
            body: add_hud,
        },
    ]
}
