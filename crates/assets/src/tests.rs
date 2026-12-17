//! Behaviour tests for the server, driven through in-memory sources and
//! temporary directories under the build's target directory.

use core::sync::atomic::{AtomicUsize, Ordering};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use renew_asset::{PackBuilder, RleCodec};

use crate::source::lock;
use crate::*;

mod behaviour;

/// A stand-in for an image: the file's bytes.
struct Texture {
    pixels: Vec<u8>,
}

impl Asset for Texture {
    fn memory_bytes(&self) -> usize {
        self.pixels.len()
    }
}

/// Loads `.tex`, counting runs and recording the order files were loaded.
#[derive(Clone, Default)]
struct TextureLoader {
    runs: Arc<AtomicUsize>,
    order: Arc<Mutex<Vec<String>>>,
}

impl AssetLoader for TextureLoader {
    type Asset = Texture;

    fn extensions(&self) -> &[&str] {
        &["tex"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Texture, BoxedError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        lock(&self.order).push(ctx.path().to_string());
        if bytes.starts_with(b"BAD") {
            return Err("the texture data is damaged".into());
        }
        Ok(Texture {
            pixels: bytes.to_vec(),
        })
    }
}

/// A material: its first line names a texture beside it.
struct Material {
    albedo: Handle<Texture>,
}

impl Asset for Material {}

struct MaterialLoader;

impl AssetLoader for MaterialLoader {
    type Asset = Material;

    fn extensions(&self) -> &[&str] {
        &["mat"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Material, BoxedError> {
        let text = core::str::from_utf8(bytes)?;
        Ok(Material {
            albedo: ctx.load_relative(text.trim()),
        })
    }
}

struct Mesh {
    vertices: u32,
}

impl Asset for Mesh {}

/// A model file: one `label count` line per mesh.
struct Model {
    meshes: Vec<Handle<Mesh>>,
}

impl Asset for Model {}

#[derive(Clone, Default)]
struct ModelLoader {
    runs: Arc<AtomicUsize>,
}

impl AssetLoader for ModelLoader {
    type Asset = Model;

    fn extensions(&self) -> &[&str] {
        &["model"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Model, BoxedError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let mut meshes = Vec::new();
        for line in core::str::from_utf8(bytes)?.lines() {
            let (label, count) = line.split_once(' ').ok_or("expected `label count`")?;
            let vertices = count.trim().parse()?;
            meshes.push(ctx.add_labeled(label, Mesh { vertices }));
        }
        Ok(Model { meshes })
    }
}

/// A file that pulls another file's text into itself.
struct Composite(String);

impl Asset for Composite {}

struct CompositeLoader;

impl AssetLoader for CompositeLoader {
    type Asset = Composite;

    fn extensions(&self) -> &[&str] {
        &["inc"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Composite, BoxedError> {
        let name = core::str::from_utf8(bytes)?.trim().to_string();
        let included = ctx.read_relative(&name)?;
        let built = ctx.cached("upper", &included, |source| Ok(source.to_ascii_uppercase()))?;
        Ok(Composite(String::from_utf8(built)?))
    }
}

/// A long sound: the loader sees only the header; the rest is streamed.
struct Stream {
    vfs: Arc<Vfs>,
    path: String,
    header: Vec<u8>,
    total: u64,
}

impl Asset for Stream {}

struct StreamLoader;

impl AssetLoader for StreamLoader {
    type Asset = Stream;

    fn extensions(&self) -> &[&str] {
        &["snd"]
    }

    fn read_limit(&self) -> Option<usize> {
        Some(4)
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Stream, BoxedError> {
        let path = ctx.path().path().to_string();
        Ok(Stream {
            total: ctx.vfs().size(&path).unwrap_or(0),
            vfs: Arc::clone(ctx.vfs()),
            header: bytes.to_vec(),
            path,
        })
    }
}

/// An atlas bakes the textures it lists, one per line, into itself. A
/// line naming another atlas nests.
struct Atlas {
    pixels: Vec<u8>,
}

impl Asset for Atlas {}

struct AtlasLoader;

impl AssetLoader for AtlasLoader {
    type Asset = Atlas;

    fn extensions(&self) -> &[&str] {
        &["atlas"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Atlas, BoxedError> {
        let mut pixels = Vec::new();
        for line in core::str::from_utf8(bytes)?.lines() {
            let path = ctx.path().resolve(line);
            if path.extension() == Some("atlas") {
                pixels.extend(ctx.load_direct::<Atlas>(path)?.pixels);
            } else {
                pixels.extend(ctx.load_direct::<Texture>(path)?.pixels);
            }
        }
        Ok(Atlas { pixels })
    }
}

/// A loader that claims a compound extension.
struct Mask;

impl Asset for Mask {}

struct MaskLoader;

impl AssetLoader for MaskLoader {
    type Asset = Mask;

    fn extensions(&self) -> &[&str] {
        &["mask.tex"]
    }

    fn load(&self, _: &[u8], _: &mut LoadContext<'_>) -> Result<Mask, BoxedError> {
        Ok(Mask)
    }
}

struct Rig {
    assets: AssetServer,
    files: MemorySource,
    textures: TextureLoader,
    models: ModelLoader,
}

fn rig(config: AssetServerConfig) -> Rig {
    let assets = AssetServer::new(config).expect("server");
    let files = MemorySource::new();
    assets.mount("base", "", 0, files.clone());
    let textures = TextureLoader::default();
    let models = ModelLoader::default();
    assets.register_loader(textures.clone());
    assets.register_loader(models.clone());
    assets.register_loader(MaterialLoader);
    assets.register_loader(CompositeLoader);
    assets.register_loader(StreamLoader);
    assets.register_loader(AtlasLoader);
    Rig {
        assets,
        files,
        textures,
        models,
    }
}

fn inline() -> Rig {
    rig(AssetServerConfig::inline())
}

/// A fresh directory for one test, under the build's target directory.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test binary path");
    let target = exe.ancestors().nth(3).expect("target directory");
    let dir = target.join("tmp").join("renew-assets-tests").join(name);
    let _ = renew_platform::fs::remove_dir_all(&dir);
    renew_platform::fs::create_dir_all(&dir).expect("scratch directory");
    dir
}

fn kinds(events: impl Iterator<Item = AssetEvent>) -> Vec<String> {
    events
        .map(|event| {
            let kind = match &event {
                AssetEvent::Loaded { .. } => "loaded",
                AssetEvent::Reloaded { .. } => "reloaded",
                AssetEvent::Unloaded { .. } => "unloaded",
                AssetEvent::Failed { .. } => "failed",
            };
            format!("{kind} {}", event.path())
        })
        .collect()
}

#[test]
fn a_dependency_loads_with_its_dependent_and_unloads_after_it() {
    let mut rig = inline();
    rig.files.insert("chars/hero.mat", "skin.tex\n");
    rig.files.insert("chars/skin.tex", "pixels");

    let hero = rig.assets.load::<Material>("chars/hero.mat");
    assert!(rig.assets.state(&hero).is_loading());
    assert!(rig.assets.get(&hero).is_none());

    rig.assets.update();
    assert!(rig.assets.state(&hero).is_loaded());
    // The texture was requested by the loader during that update.
    rig.assets.update();
    assert!(rig.assets.is_loaded_with_dependencies(&hero));
    let skin = rig.assets.get(&hero).expect("material").albedo.downgrade();
    assert_eq!(
        rig.assets
            .get_by_id::<Texture>(skin)
            .expect("texture")
            .pixels,
        b"pixels"
    );
    assert_eq!(
        kinds(rig.assets.drain_events()),
        ["loaded chars/hero.mat", "loaded chars/skin.tex"]
    );
    // Asking again shares the asset and runs no loader.
    let again = rig.assets.load::<Texture>("chars\\skin.tex");
    assert_eq!(again.id(), skin.id());
    rig.assets.update();
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 1);
    drop(again);

    // Dropping the only handle unloads the material, then what it held.
    drop(hero);
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Texture>(skin).is_none());
    assert!(matches!(rig.assets.state(skin), LoadState::NotLoaded));
    assert_eq!(
        kinds(rig.assets.drain_events()),
        ["unloaded chars/hero.mat", "unloaded chars/skin.tex"]
    );
    assert_eq!(rig.assets.stats().total_count, 0);
    assert_eq!(rig.assets.memory_used(), 0);
}

#[test]
fn one_file_yields_labelled_sub_assets_from_a_single_load() {
    let mut rig = inline();
    rig.files.insert("robot.model", "body 300\narm 120\n");

    // A sub-asset can be requested before, and without, the file's root.
    let arm = rig.assets.load::<Mesh>("robot.model#arm");
    let robot = rig.assets.load::<Model>("robot.model");
    let ghost = rig.assets.load::<Mesh>("robot.model#tail");
    let wrong = rig.assets.load::<Texture>("robot.model#body");
    rig.assets.wait_until_idle();

    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 1, "one load");
    assert_eq!(rig.assets.get(&arm).expect("arm").vertices, 120);
    let model = rig.assets.get(&robot).expect("model");
    assert_eq!(model.meshes.len(), 2);
    assert_eq!(model.meshes[1], arm, "the root refers to the same slot");
    assert_eq!(
        rig.assets.get(&model.meshes[0]).expect("body").vertices,
        300
    );
    assert_eq!(
        rig.assets.path_of(&arm).expect("path").as_str(),
        "robot.model#arm"
    );

    match rig.assets.state(&ghost) {
        LoadState::Failed(AssetError::MissingLabel { path, label }) => {
            assert_eq!((path.as_str(), label.as_str()), ("robot.model", "tail"));
        }
        other => panic!("expected a missing label, got {other:?}"),
    }
    assert!(matches!(
        rig.assets.state(&wrong),
        LoadState::Failed(AssetError::WrongType { .. })
    ));

    // The root keeps its sub-assets alive; a sub-asset outlives the root.
    let body = model.meshes[0].downgrade();
    drop(robot);
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Mesh>(body).is_none());
    assert_eq!(rig.assets.get(&arm).expect("arm survives").vertices, 120);
}

/// A label the file is known to hold, asked for again after its slot was
/// released while another asset from the same file lives on, is loaded
/// again: what is remembered about the file's labels refuses only the
/// ones it lacks, never the ones it holds.
#[test]
fn a_known_label_released_and_asked_for_again_is_loaded_again() {
    let mut rig = inline();
    rig.files.insert("robot.model", "body 300\narm 120\n");
    let body = rig.assets.load::<Mesh>("robot.model#body");
    let arm = rig.assets.load::<Mesh>("robot.model#arm");
    rig.assets.wait_until_idle();
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 1, "one load");
    let released = arm.id();
    drop(arm);
    rig.assets.update();
    assert!(matches!(rig.assets.state(released), LoadState::NotLoaded));

    let again = rig.assets.load::<Mesh>("robot.model#arm");
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&again).expect("arm again").vertices, 120);
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 2, "loaded again");
    assert_eq!(rig.assets.get(&body).expect("body lives on").vertices, 300);
    // A label the file lacks is still refused from what is remembered,
    // without loading the file a third time.
    let ghost = rig.assets.load::<Mesh>("robot.model#tail");
    rig.assets.wait_until_idle();
    assert!(matches!(
        rig.assets.state(&ghost),
        LoadState::Failed(AssetError::MissingLabel { .. })
    ));
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 2);
}

#[test]
fn failures_name_the_path_the_source_and_the_cause() {
    let mut rig = inline();
    rig.files.insert("broken.tex", "BAD");
    rig.files.insert("latin1.txt", vec![0xff, 0xfe, 0x41]);
    rig.files.insert("orphan.mat", "missing.tex");

    let error = rig
        .assets
        .load_sync::<Texture>("nowhere/x.tex")
        .unwrap_err();
    let shown = error.to_string();
    assert!(matches!(error, AssetError::NotFound { .. }), "{shown}");
    assert!(
        shown.contains("nowhere/x.tex") && shown.contains("base"),
        "{shown}"
    );

    let shown = rig
        .assets
        .load_sync::<Texture>("broken.tex")
        .unwrap_err()
        .to_string();
    assert!(
        shown.contains("broken.tex") && shown.contains("damaged"),
        "{shown}"
    );
    assert!(rig.assets.load_sync::<Text>("latin1.txt").is_err());
    rig.files.insert("bom.txt", "\u{feff}plain");
    let bom = rig.assets.load_sync::<Text>("bom.txt").expect("text");
    assert_eq!(rig.assets.get(&bom).expect("text").0, "plain");
    drop(bom);

    // The longest matching extension picks the loader: `.mask.tex` could
    // be a texture, but a loader that claims the whole of it wins.
    rig.assets.register_loader(MaskLoader);
    rig.files.insert("fog.MASK.tex", "m");
    let by_extension = rig
        .assets
        .load_untyped("fog.MASK.tex", LoadOptions::default());
    assert!(by_extension.typed::<Mask>().is_some());
    assert!(rig.assets.load_sync::<Texture>("fog.MASK.tex").is_ok());

    // No loader makes a Material out of a .tex file.
    let none = rig.assets.load::<Material>("broken.tex");
    assert!(matches!(
        rig.assets.state(&none),
        LoadState::Failed(AssetError::NoLoader { .. })
    ));

    // The asset itself loads; the failure is in what it depends on.
    let orphan = rig.assets.load::<Material>("orphan.mat");
    rig.assets.wait_until_idle();
    assert!(rig.assets.state(&orphan).is_loaded());
    match rig.assets.state_with_dependencies(&orphan) {
        LoadState::Failed(AssetError::Dependency { dependency, .. }) => {
            assert_eq!(dependency, "missing.tex");
        }
        other => panic!("expected a failed dependency, got {other:?}"),
    }
    assert!(rig.assets.load_sync::<Material>("orphan.mat").is_err());
    let failed = kinds(rig.assets.drain_events())
        .into_iter()
        .filter(|kind| kind.starts_with("failed"))
        .count();
    assert_eq!(failed, 5);
}

#[test]
fn a_changed_file_reloads_in_place_behind_the_same_handle() {
    let mut rig = rig(AssetServerConfig {
        hot_reload: true,
        ..AssetServerConfig::inline()
    });
    rig.files.insert("ui/logo.tex", "v1");
    rig.files.insert("notes/all.inc", "part.txt");
    rig.files.insert("notes/part.txt", "first");
    let cache = Arc::new(ArtifactCache::in_memory());
    rig.assets.set_artifact_cache(Some(Arc::clone(&cache)));

    let logo = rig
        .assets
        .load_sync::<Texture>("ui/logo.tex")
        .expect("logo");
    let notes = rig
        .assets
        .load_sync::<Composite>("notes/all.inc")
        .expect("notes");
    assert_eq!(rig.assets.get(&notes).expect("notes").0, "FIRST");
    rig.assets.drain_events().for_each(drop);

    // Nothing changed: polling reloads nothing.
    rig.assets.update();
    assert!(rig.assets.is_idle());

    rig.files.insert("ui/logo.tex", "version two");
    rig.assets.update(); // notices and queues
    rig.assets.update(); // loads and applies
    assert_eq!(rig.assets.get(&logo).expect("logo").pixels, b"version two");
    assert_eq!(rig.assets.version(&logo), 1);
    assert_eq!(kinds(rig.assets.drain_events()), ["reloaded ui/logo.tex"]);

    // A file that was read into an asset reloads that asset.
    rig.files.insert("notes/part.txt", "second");
    assert_eq!(rig.assets.check_for_changes(), 1);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&notes).expect("notes").0, "SECOND");
    assert_eq!(cache.misses(), 2, "each distinct source was built once");

    // A reload that fails keeps the old value and says so.
    rig.files.insert("ui/logo.tex", "BAD");
    rig.assets.check_for_changes();
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&logo).expect("logo").pixels, b"version two");
    assert!(rig.assets.state(&logo).is_loaded());
    let events = kinds(rig.assets.drain_events());
    assert_eq!(
        events.last().map(String::as_str),
        Some("failed ui/logo.tex")
    );

    // A file that was missing loads by itself once it appears.
    let late = rig.assets.load::<Texture>("ui/late.tex");
    rig.assets.wait_until_idle();
    assert!(rig.assets.state(&late).is_failed());
    rig.files.insert("ui/late.tex", "arrived");
    assert_eq!(rig.assets.check_for_changes(), 1);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&late).expect("late").pixels, b"arrived");
    assert_eq!(rig.assets.version(&late), 0, "a first value, not a reload");

    // A forced reload of an unchanged file still reloads it.
    rig.files.insert("ui/logo.tex", "v3");
    rig.assets.check_for_changes();
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.reload("ui/logo.tex"), 1);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.version(&logo), 3);
}

#[test]
fn a_loose_file_edited_on_disk_is_picked_up() {
    let dir = scratch("hot-reload");
    renew_platform::fs::create_dir_all(&dir.join("levels")).expect("folder");
    let file = dir.join("levels").join("one.txt");
    renew_platform::fs::write(&file, b"old").expect("write");

    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("loose", "game", 0, DirectorySource::new(&dir));
    let level = assets
        .load_sync::<Text>("game/levels/one.txt")
        .expect("level");
    assert_eq!(assets.get(&level).expect("text").0, "old");
    assert_eq!(assets.vfs().list("game"), ["game/levels/one.txt"]);
    assert_eq!(assets.check_for_changes(), 0);

    // A loose folder forgives letter case on some systems; a strict
    // source never does. Ranges read without the rest of the file.
    let strict = DirectorySource::new(&dir).strict_case(true);
    assert!(strict.exists("levels/one.txt"));
    assert!(!strict.exists("Levels/one.txt"));
    assert_eq!(strict.read("levels/ONE.txt"), Err(SourceError::NotFound));
    assert_eq!(
        strict.read_range("levels/one.txt", 1, 10).expect("range"),
        b"ld"
    );
    assert_eq!(strict.size("levels/one.txt"), Some(3));

    // A different length changes the stamp even on a coarse clock.
    renew_platform::fs::write(&file, b"new and longer").expect("write");
    assert_eq!(assets.check_for_changes(), 1);
    assets.wait_until_idle();
    assert_eq!(assets.get(&level).expect("text").0, "new and longer");
    assert_eq!(assets.version(&level), 1);
}

#[test]
fn mounts_overlay_by_priority_and_list_and_glob_the_union() {
    let base = MemorySource::new();
    base.insert("tex/a.png", "base a");
    base.insert("tex/ui/b.png", "base b");
    base.insert("readme.md", "base");
    let patch = MemorySource::new();
    patch.insert("tex/a.png", "patched a");
    let dlc = MemorySource::new();
    dlc.insert("c.jpg", "dlc c");

    let mut vfs = Vfs::new();
    vfs.mount("base", "", 0, base);
    vfs.mount("patch", "", 10, patch.clone());
    vfs.mount("dlc", "tex/extra", 0, dlc);

    assert_eq!(vfs.read("tex/a.png").expect("read"), b"patched a");
    assert_eq!(vfs.provider("tex/a.png"), Some("patch"));
    assert_eq!(vfs.providers("tex/a.png"), ["patch", "base"]);
    assert_eq!(vfs.read("/tex/./ui/../ui/b.png").expect("read"), b"base b");
    assert_eq!(vfs.read("tex/extra/c.jpg").expect("read"), b"dlc c");
    assert_eq!(
        vfs.list("tex"),
        ["tex/a.png", "tex/extra/c.jpg", "tex/ui/b.png"]
    );
    assert_eq!(
        vfs.glob("tex/**/*.{png,jpg}").expect("glob"),
        ["tex/a.png", "tex/extra/c.jpg", "tex/ui/b.png"]
    );
    assert_eq!(vfs.glob("*.md").expect("glob"), ["readme.md"]);
    assert_eq!(
        vfs.children("tex"),
        [
            ("a.png".to_string(), false),
            ("extra".to_string(), true),
            ("ui".to_string(), true)
        ]
    );

    let shown = vfs.read("tex/missing.png").unwrap_err().to_string();
    assert!(
        shown.contains("tex/missing.png") && shown.contains("patch, base"),
        "{shown}"
    );

    // A patch can remove a file the base still holds; its own files and
    // the mounts above it are unaffected.
    assert!(vfs.hide("patch", "readme.md"));
    assert!(vfs.hide("patch", "tex/a.png"));
    assert!(!vfs.hide("no such mount", "readme.md"));
    assert!(!vfs.exists("readme.md"));
    assert_eq!(vfs.glob("*.md").expect("glob"), Vec::<String>::new());
    let shown = vfs.read("readme.md").unwrap_err().to_string();
    assert!(
        shown.contains("patch") && !shown.contains("base"),
        "{shown}"
    );
    assert_eq!(vfs.providers("tex/a.png"), ["patch"]);
    assert_eq!(vfs.list("tex").len(), 3);
    assert!(vfs.unhide("patch", "readme.md"));
    assert!(vfs.unhide("patch", "tex/a.png"));
    assert_eq!(vfs.read("readme.md").expect("read"), b"base");

    // The fingerprint follows the mount that serves the file.
    let before = vfs.fingerprint("tex/a.png");
    patch.remove("tex/a.png");
    assert_eq!(vfs.read("tex/a.png").expect("read"), b"base a");
    assert_ne!(vfs.fingerprint("tex/a.png"), before);
    assert!(vfs.unmount("patch"));
    assert_eq!(vfs.providers("tex/a.png"), ["base"]);
}

#[test]
fn a_directory_packs_deterministically_and_serves_as_a_source() {
    let files = MemorySource::new();
    files.insert("tables/items.txt", "sword,10\nshield,4\n");
    files.insert("mask/empty.tex", vec![0u8; 20_000]);
    files.insert("music/theme.ogg", vec![3u8; 500]);
    let options = PackOptions {
        alignment: Some(4096),
        codec: Some(&RleCodec),
        stored_extensions: &["ogg"],
        ..PackOptions::default()
    };
    let packed = pack_source(&files, &options).expect("pack");
    assert_eq!(packed, pack_source(&files, &options).expect("pack"));
    assert!(packed.len() < 20_000, "the mask compressed");

    // Served from memory.
    let source = PackSource::from_bytes(packed.clone())
        .expect("pack source")
        .with_codec(Arc::new(RleCodec));
    assert_eq!(source.len(), 3);
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.register_loader(TextureLoader::default());
    assets.mount("pack", "", 0, source);
    let mask = assets.load_sync::<Texture>("mask/empty.tex").expect("mask");
    assert_eq!(assets.get(&mask).expect("mask").pixels, vec![0u8; 20_000]);
    let items = assets.load_sync::<Text>("tables/items.txt").expect("items");
    assert!(assets.get(&items).expect("items").0.starts_with("sword"));
    assert_eq!(
        assets.vfs().glob("**/*.ogg").expect("glob"),
        ["music/theme.ogg"]
    );

    // Served from disk, one entry at a time; and a real directory packs
    // to the same bytes as the same files in memory.
    let dir = scratch("pack");
    let tree = dir.join("tree");
    for path in files.list().expect("list") {
        let real = tree.join(&path);
        renew_platform::fs::create_dir_all(real.parent().expect("parent")).expect("folder");
        renew_platform::fs::write(&real, &files.read(&path).expect("read")).expect("write");
    }
    assert_eq!(pack_directory(&tree, &options).expect("pack"), packed);
    // Written straight to a file, one input at a time, it is the same pack.
    let pack_file = dir.join("game.pack");
    let written = pack_directory_to_file(&tree, &options, &pack_file).expect("pack to file");
    assert_eq!(written, packed.len() as u64);
    assert_eq!(renew_platform::fs::read(&pack_file).expect("read"), packed);
    let mut streamed = Vec::new();
    pack_source_to(&files, &options, |piece| {
        streamed.extend_from_slice(piece);
        Ok(())
    })
    .expect("stream");
    assert_eq!(streamed, packed);
    let on_disk = PackSource::open(&pack_file)
        .expect("open")
        .with_codec(Arc::new(RleCodec));
    // A stored entry is ranged straight off the disk, a compressed one
    // after decoding; both clamp at the entry's end.
    assert_eq!(
        on_disk.read_range("tables/items.txt", 6, 2).expect("range"),
        b"10"
    );
    assert_eq!(
        on_disk
            .read_range("music/theme.ogg", 498, 64)
            .expect("range"),
        [3u8, 3]
    );
    assert_eq!(
        on_disk
            .read_range("mask/empty.tex", 19_990, 64)
            .expect("range"),
        vec![0u8; 10]
    );
    assert_eq!(
        on_disk.read("music/theme.ogg").expect("read"),
        vec![3u8; 500]
    );
    assert_eq!(
        on_disk.read("mask/empty.tex").expect("read"),
        vec![0u8; 20_000]
    );
    assert_eq!(on_disk.read("nope"), Err(SourceError::NotFound));
    // Without the codec the compressed entry is refused by name.
    let bare = PackSource::open(&pack_file).expect("open");
    let shown = bare.read("mask/empty.tex").unwrap_err().to_string();
    assert!(
        shown.contains("mask/empty.tex") && shown.contains("RLE1"),
        "{shown}"
    );

    // A truncated pack file is refused when it is opened.
    let cut = dir.join("cut.pack");
    renew_platform::fs::write(&cut, &packed[..packed.len() - 10]).expect("write");
    assert!(matches!(
        PackSource::open(&cut),
        Err(SourceError::Corrupt { .. })
    ));

    // A format-1 pack is a source too, from memory or from disk.
    let mut legacy = PackBuilder::new();
    legacy.insert("a/b.txt", b"legacy").expect("insert");
    let legacy = legacy.finish().expect("finish");
    let legacy_file = dir.join("legacy.pack");
    renew_platform::fs::write(&legacy_file, &legacy).expect("write");
    let opened = PackSource::open(&legacy_file).expect("open");
    assert_eq!(opened.read("a/b.txt").expect("read"), b"legacy");
    let legacy = PackSource::from_bytes(legacy).expect("source");
    assert_eq!(legacy.read("a/b.txt").expect("read"), b"legacy");
    assert_eq!(legacy.list().expect("list"), ["a/b.txt"]);

    // The manifest of a source keeps ids across rebuilds.
    let manifest = manifest_of_source(&files, None).expect("manifest");
    files.insert("new.txt", "x");
    let rebuilt = manifest_of_source(&files, Some(&manifest)).expect("manifest");
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(
        rebuilt.id_of("tables/items.txt"),
        manifest.id_of("tables/items.txt")
    );
    assert_ne!(
        rebuilt
            .entry(rebuilt.id_of("new.txt").expect("id"))
            .expect("entry")
            .content_hash,
        0
    );
}

#[test]
fn a_budget_caches_unreferenced_assets_and_evicts_the_oldest() {
    let mut rig = rig(AssetServerConfig {
        memory_budget: Some(250),
        ..AssetServerConfig::inline()
    });
    for name in ["a", "b", "c"] {
        rig.files.insert(&format!("{name}.tex"), vec![1u8; 100]);
    }
    let a = rig.assets.load_sync::<Texture>("a.tex").expect("a");
    let b = rig.assets.load_sync::<Texture>("b.tex").expect("b");
    let (weak_a, weak_b) = (a.downgrade(), b.downgrade());

    // Released but under budget: both stay cached and come back for free.
    drop(a);
    rig.assets.update();
    drop(b);
    rig.assets.update();
    assert_eq!(rig.assets.memory_used(), 200);
    assert_eq!(rig.assets.stats().unreferenced_count, 2);
    let b = rig.assets.load::<Texture>("b.tex");
    assert_eq!(b.id(), weak_b.id());
    assert!(rig.assets.get(&b).is_some(), "served from the cache");
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 2);

    // A third asset goes over budget: the unreferenced one is evicted,
    // the referenced ones stay.
    let c = rig.assets.load_sync::<Texture>("c.tex").expect("c");
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Texture>(weak_a).is_none());
    assert!(rig.assets.get(&b).is_some() && rig.assets.get(&c).is_some());
    assert_eq!(rig.assets.memory_used(), 200);

    let stats = rig.assets.stats();
    let row = stats
        .per_type
        .iter()
        .find(|row| row.type_name.ends_with("Texture"))
        .expect("texture row");
    assert_eq!((row.count, row.loaded, row.bytes), (2, 2, 200));

    // Without a budget nothing is kept that nothing references.
    drop(b);
    rig.assets.update();
    assert_eq!(rig.assets.memory_used(), 200);
    rig.assets.set_memory_budget(None);
    assert_eq!(rig.assets.memory_used(), 100);
    let listed = rig.assets.assets();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].path.as_str(),
            listed[0].bytes,
            listed[0].referenced
        ),
        ("c.tex", 100, true)
    );
}

#[test]
fn an_unload_delay_bridges_a_scene_change_and_placeholders_stand_in() {
    let mut rig = rig(AssetServerConfig {
        unload_delay_updates: 3,
        ..AssetServerConfig::inline()
    });
    rig.files.insert("shared.tex", "shared");
    rig.files.insert("old.tex", "old");
    let shared = rig
        .assets
        .load_sync::<Texture>("shared.tex")
        .expect("shared");
    let old = rig.assets.load_sync::<Texture>("old.tex").expect("old");
    let (weak_shared, weak_old) = (shared.downgrade(), old.downgrade());

    // The old scene lets go of everything; the new one asks a moment later.
    drop((shared, old));
    rig.assets.update();
    rig.assets.update();
    let shared = rig.assets.requester().load::<Texture>("shared.tex");
    assert_eq!(shared.id(), weak_shared.id());
    assert!(rig.assets.get(&shared).is_some(), "still there, no reload");
    for _ in 0..3 {
        rig.assets.update();
    }
    assert!(rig.assets.get_by_id::<Texture>(weak_old).is_none());
    assert!(rig.assets.get(&shared).is_some());
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 2);

    // A placeholder answers for an asset that is not there yet.
    let checker = rig.assets.add(Texture {
        pixels: b"checker".to_vec(),
    });
    rig.assets.set_placeholder(&checker);
    let missing = rig.assets.load::<Texture>("missing.tex");
    assert!(rig.assets.get(&missing).is_none());
    assert_eq!(
        rig.assets
            .get_or_placeholder(&missing)
            .expect("stand-in")
            .pixels,
        b"checker"
    );
    assert_eq!(
        rig.assets.get_or_placeholder(&shared).expect("real").pixels,
        b"shared"
    );
}

#[test]
fn groups_report_progress_and_priorities_order_the_queue() {
    let mut rig = rig(AssetServerConfig {
        inline_loads_per_update: 1,
        ..AssetServerConfig::inline()
    });
    for name in ["low", "normal", "high", "skipped", "dropped"] {
        rig.files.insert(&format!("{name}.tex"), name);
    }
    rig.files.insert("m.mat", "high.tex");

    let group = rig.assets.create_group();
    let in_group = LoadOptions::in_group(group);
    let low = rig.assets.load_with::<Texture>(
        "low.tex",
        LoadOptions {
            priority: Priority::LOW,
            ..in_group
        },
    );
    let normal = rig.assets.load_with::<Texture>("normal.tex", in_group);
    let skipped = rig.assets.load_with::<Texture>("skipped.tex", in_group);
    let material = rig.assets.load_with::<Material>(
        "m.mat",
        LoadOptions {
            priority: Priority::HIGH,
            ..in_group
        },
    );
    // Dropping the only handle to a queued load cancels it silently.
    drop(rig.assets.load::<Texture>("dropped.tex"));
    assert_eq!(
        rig.assets.group_progress(group),
        LoadProgress {
            total: 4,
            loaded: 0,
            failed: 0
        }
    );

    rig.assets.cancel(&skipped);
    assert!(matches!(
        rig.assets.state(&skipped),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));

    rig.assets.update(); // m.mat (high), which requests high.tex at its priority
    let progress = rig.assets.group_progress(group);
    assert_eq!(
        (progress.total, progress.loaded, progress.failed),
        (5, 1, 1)
    );
    assert!(!progress.is_done());
    rig.assets.set_priority(&low, Priority::CRITICAL);
    for _ in 0..3 {
        rig.assets.update();
    }
    let progress = rig.assets.group_progress(group);
    assert!(progress.is_done());
    assert!((progress.fraction() - 1.0).abs() < f32::EPSILON);
    assert_eq!(
        *lock(&rig.textures.order),
        ["low.tex", "high.tex", "normal.tex"],
        "raised, then inherited-high, then normal; cancelled loads never ran"
    );

    // The group keeps its members alive until it is released.
    let weak = normal.downgrade();
    drop((low, normal, skipped, material));
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Texture>(weak).is_some());
    rig.assets.release_group(group);
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Texture>(weak).is_none());
    assert_eq!(rig.assets.stats().total_count, 0);
}

#[test]
fn background_threads_load_while_the_main_thread_only_polls() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 3,
        ..AssetServerConfig::default()
    });
    for index in 0..40 {
        rig.files
            .insert(&format!("set/{index}.mat"), format!("{index}.tex"));
        rig.files.insert(&format!("set/{index}.tex"), vec![7u8; 64]);
    }
    let group = rig.assets.create_group();
    let handles = rig
        .assets
        .load_glob("set/*.mat", LoadOptions::in_group(group))
        .expect("glob");
    assert_eq!(handles.len(), 40);

    // Poll as a frame loop would; update() itself never loads.
    let mut polls = 0u32;
    while !(rig.assets.group_progress(group).is_done() && rig.assets.is_idle()) {
        rig.assets.update();
        std::thread::yield_now();
        polls += 1;
        assert!(polls < 50_000_000, "the background loads never finished");
    }
    rig.assets.update();
    let progress = rig.assets.group_progress(group);
    assert_eq!(
        (progress.total, progress.loaded, progress.failed),
        (80, 80, 0)
    );
    for handle in &handles {
        assert!(rig.assets.is_loaded_with_dependencies(handle));
    }
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 40);

    // A blocking load works beside the background threads.
    rig.files.insert("late.mat", "set/0.tex");
    let late = rig.assets.load_sync::<Material>("late.mat").expect("late");
    assert!(rig.assets.is_loaded_with_dependencies(&late));
}

#[test]
fn ids_resolve_through_the_manifest_and_runtime_assets_need_no_file() {
    let mut rig = inline();
    rig.files.insert("chars/hero.mat", "skin.tex");
    rig.files.insert("chars/skin.tex", "pixels");
    let hero = rig
        .assets
        .load_sync::<Material>("chars/hero.mat")
        .expect("hero");

    let manifest = rig.assets.export_manifest();
    let hero_id = manifest.id_of("chars/hero.mat").expect("hero id");
    let skin_id = manifest.id_of("chars/skin.tex").expect("skin id");
    assert_eq!(manifest.dependencies(hero_id), [skin_id]);

    // The id still resolves after the file moves.
    let mut moved = Manifest::parse(&manifest.to_text()).expect("parse");
    rig.files.insert("actors/skin.tex", "moved pixels");
    assert!(moved.rename("chars/skin.tex", "actors/skin.tex"));
    rig.assets.set_manifest(moved);
    let skin = rig.assets.load_by_id::<Texture>(skin_id).expect("known id");
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&skin).expect("skin").pixels, b"moved pixels");
    assert!(matches!(
        rig.assets.load_by_id::<Texture>(AssetId(1)),
        Err(AssetError::UnknownId { .. })
    ));
    drop(hero);

    // A value made at runtime behaves like any other asset.
    let made = rig.assets.add(Texture {
        pixels: vec![1, 2, 3],
    });
    assert!(rig.assets.state(&made).is_loaded());
    rig.assets.insert(&made, Texture { pixels: vec![9] });
    assert_eq!(rig.assets.get(&made).expect("made").pixels, [9]);
    assert_eq!(rig.assets.version(&made), 1);
    assert!(
        rig.assets
            .handle_for::<Texture>("actors/skin.tex")
            .is_some()
    );
    assert!(
        rig.assets
            .handle_for::<Texture>("never/asked.tex")
            .is_none()
    );
    let weak = made.downgrade();
    assert_eq!(rig.assets.upgrade(weak), Some(made.clone()));
    drop(made);
    rig.assets.update();
    assert!(rig.assets.get_by_id::<Texture>(weak).is_none());
    assert!(rig.assets.upgrade(weak).is_none());

    // With a manifest, a whole dependency tree is requested up front,
    // and tagged sets load by name.
    let mut fresh = inline();
    fresh.files.insert("chars/hero.mat", "skin.tex");
    fresh.files.insert("chars/skin.tex", "pixels");
    let mut manifest = manifest;
    manifest.add_tag(skin_id, "boot");
    fresh.files.insert("manifest.txt", manifest.to_text());
    fresh
        .assets
        .read_manifest("manifest.txt")
        .expect("manifest");
    assert_eq!(fresh.assets.manifest(), &manifest);
    assert!(fresh.assets.read_manifest("chars/skin.tex").is_err());
    let boot = fresh.assets.load_tagged("boot", LoadOptions::default());
    assert_eq!(boot.len(), 1);
    assert!(boot[0].typed::<Texture>().is_some());
    let group = fresh.assets.create_group();
    let hero = fresh
        .assets
        .load_by_id_with::<Material>(hero_id, LoadOptions::in_group(group))
        .expect("known id");
    assert_eq!(fresh.assets.group_progress(group).total, 2);
    fresh.assets.wait_until_idle();
    assert!(fresh.assets.is_loaded_with_dependencies(&hero));
    assert_eq!(fresh.assets.group_progress(group).loaded, 2);
    assert_eq!(fresh.textures.runs.load(Ordering::Relaxed), 1);
}

#[test]
fn large_content_streams_by_range_and_loaders_can_bake_other_files() {
    let mut rig = inline();
    rig.files.insert("music/theme.snd", "HEADsamples-go-here");
    rig.files.insert(
        "ui/sheet.atlas",
        "a.tex
more.atlas
",
    );
    rig.files.insert(
        "ui/more.atlas",
        "b.tex
",
    );
    rig.files.insert("ui/a.tex", "AA");
    rig.files.insert("ui/b.tex", "BB");
    rig.files.insert("ui/loop.atlas", "loop.atlas");

    // The loader was handed four bytes; the rest is fetched on demand.
    let theme = rig
        .assets
        .load_sync::<Stream>("music/theme.snd")
        .expect("theme");
    let stream = rig.assets.get(&theme).expect("stream");
    assert_eq!((stream.header.as_slice(), stream.total), (&b"HEAD"[..], 19));
    let range = |offset, len| {
        stream
            .vfs
            .read_range(&stream.path, offset, len)
            .expect("range")
    };
    assert_eq!(range(4, 7), b"samples");
    assert_eq!(range(15, 100), b"here");
    assert_eq!(range(99, 4), b"");

    // Direct loads return values, nest, and create no slots of their own.
    let sheet = rig
        .assets
        .load_sync::<Atlas>("ui/sheet.atlas")
        .expect("atlas");
    assert_eq!(rig.assets.get(&sheet).expect("atlas").pixels, b"AABB");
    assert_eq!(rig.assets.stats().total_count, 2);

    // A baked input that changes reloads the asset that baked it.
    rig.files.insert("ui/b.tex", "bbb");
    assert_eq!(rig.assets.check_for_changes(), 1);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&sheet).expect("atlas").pixels, b"AAbbb");

    // A file that includes itself is an error, not a stack overflow.
    let shown = rig
        .assets
        .load_sync::<Atlas>("ui/loop.atlas")
        .unwrap_err()
        .to_string();
    assert!(
        shown.contains("ui/loop.atlas") && shown.contains("deep"),
        "{shown}"
    );
}

/// Runs the server against a real tree of files when
/// `RENEW_ASSETS_SCALE_DIR` names one; otherwise does nothing. Optional:
/// `RENEW_ASSETS_SCALE_GLOB` (default `**/*`) picks the files, and
/// `RENEW_ASSETS_SCALE_PACK=1` also packs them and reads the pack back.
/// A summary is written to the test scratch directory.
#[test]
fn a_real_asset_tree_streams_through_a_memory_budget() {
    use core::fmt::Write as _;

    let Ok(dir) = std::env::var("RENEW_ASSETS_SCALE_DIR") else {
        return;
    };
    let pattern = std::env::var("RENEW_ASSETS_SCALE_GLOB").unwrap_or_else(|_| "**/*".to_string());
    let budget = 128 * 1024 * 1024;
    let window = 16;
    let mut assets = AssetServer::new(AssetServerConfig {
        background_threads: 4,
        memory_budget: Some(budget),
        ..AssetServerConfig::default()
    })
    .expect("server");
    assets.mount("tree", "", 0, DirectorySource::new(&dir));
    let vfs = assets.vfs();
    let listed = vfs.list("").len();
    let files = vfs.glob(&pattern).expect("glob");
    assert!(!files.is_empty(), "`{pattern}` matched nothing under {dir}");

    // Stream through the files a window at a time, as a game streaming a
    // world would: request ahead, use, let go.
    let mut in_flight: std::collections::VecDeque<(String, Handle<Bytes>)> =
        std::collections::VecDeque::new();
    let (mut loaded, mut total, mut peak, mut largest) = (0usize, 0u64, 0usize, 0u64);
    let mut next = files.iter();
    loop {
        while in_flight.len() < window
            && let Some(path) = next.next()
        {
            in_flight.push_back((path.clone(), assets.load::<Bytes>(path)));
        }
        let Some((path, handle)) = in_flight.front() else {
            break;
        };
        assets.update();
        peak = peak.max(assets.memory_used());
        match assets.state(handle) {
            LoadState::Loading => std::thread::yield_now(),
            LoadState::Loaded => {
                let size = vfs.size(path).expect("size");
                let bytes = assets.get(handle).expect("bytes");
                assert_eq!(bytes.0.len() as u64, size, "{path}");
                loaded += 1;
                total += size;
                largest = largest.max(size);
                in_flight.pop_front();
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    assets.update();
    let unloaded = assets
        .drain_events()
        .filter(|event| matches!(event, AssetEvent::Unloaded { .. }))
        .count();
    assert_eq!(loaded, files.len());
    assert!(
        assets.memory_used() <= budget,
        "the cache respects the budget"
    );
    let slack = usize::try_from(largest).expect("size") * (window + 1);
    assert!(
        peak <= budget + slack,
        "peak {peak} exceeds budget plus window"
    );

    let mut report = String::new();
    let _ = writeln!(report, "tree: {dir}\npattern: {pattern}");
    let _ = writeln!(
        report,
        "files listed: {listed}, matched and loaded: {loaded}"
    );
    let _ = writeln!(report, "bytes loaded: {total}, largest file: {largest}");
    let _ = writeln!(report, "budget: {budget}, peak in memory: {peak}");
    let _ = writeln!(
        report,
        "left cached: {}, unloaded along the way: {unloaded}",
        assets.memory_used()
    );

    let scratch = scratch("scale");
    if std::env::var("RENEW_ASSETS_SCALE_PACK").is_ok() {
        let include = Glob::new(&pattern).expect("glob");
        let options = PackOptions {
            alignment: Some(4096),
            codec: Some(&RleCodec),
            include: Some(&include),
            ..PackOptions::default()
        };
        let packed = pack_directory(std::path::Path::new(&dir), &options).expect("pack");
        let pack_file = scratch.join("tree.pack");
        renew_platform::fs::write(&pack_file, &packed).expect("write");
        let _ = writeln!(report, "pack bytes: {}", packed.len());
        drop(packed);
        let pack = PackSource::open(&pack_file)
            .expect("open")
            .with_codec(Arc::new(RleCodec));
        assert_eq!(pack.len(), files.len());
        let mut compared = 0;
        for path in files.iter().step_by(files.len().div_ceil(40).max(1)) {
            assert_eq!(
                pack.read(path).expect("entry"),
                vfs.read(path).expect("file"),
                "{path}"
            );
            compared += 1;
        }
        let _ = writeln!(
            report,
            "entries read back from the pack on disk and compared: {compared}"
        );
        let _ = renew_platform::fs::remove_file(&pack_file);
    }
    renew_platform::fs::write(&scratch.join("report.txt"), report.as_bytes()).expect("report");
}

/// Requests, drops, cancellations, edits and reloads in a seeded random
/// order, with loads racing on background threads. Whatever the
/// interleaving, letting go of everything must leave nothing behind.
#[test]
fn a_storm_of_requests_and_drops_leaves_nothing_behind() {
    for (seed, budget, delay) in [(1u64, None, 0), (2, Some(600), 0), (3, None, 2)] {
        let mut rig = rig(AssetServerConfig {
            background_threads: 3,
            hot_reload: true,
            memory_budget: budget,
            unload_delay_updates: delay,
            reload_handle_dependents: seed == 1,
            ..AssetServerConfig::default()
        });
        for index in 0..12 {
            rig.files
                .insert(&format!("t/{index}.tex"), vec![1u8; 50 + index]);
            rig.files
                .insert(&format!("m/{index}.mat"), format!("../t/{}.tex", index % 5));
            rig.files
                .insert(&format!("o/{index}.model"), "a 1\nb 2\nc 3\n");
            rig.files
                .insert(&format!("o/{index}.atlas"), format!("../t/{index}.tex\n"));
        }
        let group = rig.assets.create_group();
        let mut held: Vec<UntypedHandle> = Vec::new();
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = |bound: usize| {
            // xorshift64: plenty for choosing operations.
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            usize::try_from(random % bound as u64).expect("small")
        };
        for step in 0..1500 {
            let index = next(12);
            match next(12) {
                0 => held.push(
                    rig.assets
                        .load::<Texture>(format!("t/{index}.tex"))
                        .untyped(),
                ),
                1 => held.push(
                    rig.assets
                        .load::<Material>(format!("m/{index}.mat"))
                        .untyped(),
                ),
                2 => held.push(
                    rig.assets
                        .load::<Model>(format!("o/{index}.model"))
                        .untyped(),
                ),
                3 => held.push(
                    rig.assets
                        .load::<Mesh>(format!("o/{index}.model#b"))
                        .untyped(),
                ),
                4 => held.push(
                    rig.assets
                        .load::<Atlas>(format!("o/{index}.atlas"))
                        .untyped(),
                ),
                5 => {
                    let options = LoadOptions {
                        priority: Priority(i32::try_from(index).expect("small")),
                        group: (index % 3 == 0).then_some(group),
                    };
                    held.push(rig.assets.load_untyped(format!("t/{index}.tex"), options));
                }
                6 | 7 if !held.is_empty() => {
                    held.swap_remove(next(held.len()));
                }
                8 if !held.is_empty() => {
                    let victim = held[next(held.len())].id();
                    rig.assets.cancel(victim);
                }
                9 => {
                    rig.files
                        .insert(&format!("t/{index}.tex"), vec![2u8; 40 + step % 30]);
                }
                10 => {
                    rig.assets.reload(&format!("o/{index}.model"));
                }
                _ => {}
            }
            if step % 3 == 0 {
                rig.assets.update();
            }
        }

        assert_nothing_is_left(&mut rig, held, group, seed);
    }
}

/// Wait for everything `held` to settle, let go of it all, and check the
/// server holds nothing afterwards.
fn assert_nothing_is_left(rig: &mut Rig, mut held: Vec<UntypedHandle>, group: GroupId, seed: u64) {
    // Everything that was asked for settles one way or the other.
    rig.assets.wait_until_idle();
    for handle in &held {
        assert!(
            !rig.assets.state(handle).is_loading(),
            "seed {seed}: {handle:?}"
        );
    }

    // And once nothing is held, nothing remains.
    held.clear();
    rig.assets.release_group(group);
    rig.assets.set_memory_budget(None);
    for _ in 0..8 {
        rig.assets.wait_until_idle();
        rig.assets.update();
    }
    rig.assets.trim();
    let stats = rig.assets.stats();
    assert_eq!(
        stats.total_count,
        0,
        "seed {seed}: {:?}",
        rig.assets.assets()
    );
    assert_eq!(rig.assets.memory_used(), 0, "seed {seed}");
    assert!(rig.assets.is_idle());
}

#[test]
fn handle_dependents_reload_only_when_asked_to() {
    for cascade in [false, true] {
        let mut rig = rig(AssetServerConfig {
            reload_handle_dependents: cascade,
            ..AssetServerConfig::inline()
        });
        rig.files.insert("m.mat", "t.tex");
        rig.files.insert("t.tex", "one");
        let material = rig.assets.load_sync::<Material>("m.mat").expect("material");
        let texture = rig.assets.get(&material).expect("material").albedo.clone();

        rig.files.insert("t.tex", "two");
        assert_eq!(rig.assets.check_for_changes(), 1);
        rig.assets.wait_until_idle();
        // Either way the material sees the new texture through its handle.
        assert_eq!(rig.assets.get(&texture).expect("texture").pixels, b"two");
        assert_eq!(rig.assets.version(&texture), 1);
        assert_eq!(rig.assets.version(&material), u32::from(cascade));
        assert_eq!(rig.assets.iter::<Texture>().count(), 1);
        assert_eq!(
            rig.assets
                .iter::<Material>()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            [material.id()]
        );
    }
}

#[test]
fn the_server_and_its_handles_cross_threads() {
    fn sendable<T: Send>() {}
    fn shareable<T: Send + Sync>() {}
    sendable::<AssetServer>();
    shareable::<Handle<Texture>>();
    shareable::<WeakHandle<Texture>>();
    shareable::<UntypedHandle>();
    shareable::<AssetRequester>();
    shareable::<Vfs>();
}

#[test]
fn an_artefact_cache_on_disk_survives_restarts_and_distrusts_damage() {
    let dir = scratch("artefacts");
    let key = ArtifactKey::new(b"source bytes", "mesh-baker/lods", 3);
    let other_version = ArtifactKey::new(b"source bytes", "mesh-baker/lods", 4);

    let first = ArtifactCache::directory(&dir);
    assert!(first.get(&key).is_none());
    first.put(&key, b"baked").expect("put");

    // A new process finds what the last one stored — for that version only.
    let second = ArtifactCache::directory(&dir);
    assert_eq!(second.get(&key).as_deref(), Some(&b"baked"[..]));
    assert!(second.get(&other_version).is_none());
    assert_eq!((second.hits(), second.misses()), (1, 1));

    // A damaged artefact reads as a miss and is rebuilt.
    let stored = renew_platform::fs::walk_dir(&dir, 4)
        .expect("walk")
        .into_iter()
        .find(|entry| !entry.is_dir)
        .expect("the artefact file");
    let mut bytes = renew_platform::fs::read(&stored.path).expect("read");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    renew_platform::fs::write(&stored.path, &bytes).expect("write");
    let rebuilt = second
        .get_or_build(&key, || Ok(b"baked again".to_vec()))
        .expect("build");
    assert_eq!(rebuilt, b"baked again");
    assert_eq!(second.get(&key).as_deref(), Some(&b"baked again"[..]));
}

#[test]
fn polling_a_few_files_per_update_still_reaches_every_file() {
    let mut rig = rig(AssetServerConfig {
        hot_reload: true,
        watch_files_per_update: 1,
        ..AssetServerConfig::inline()
    });
    let handles: Vec<Handle<Text>> = (0..5)
        .map(|index| {
            let path = format!("notes/{index}.txt");
            rig.files.insert(&path, "old");
            rig.assets.load::<Text>(path)
        })
        .collect();
    rig.assets.wait_until_idle();

    // One file is checked per update, so a change is noticed within one
    // round of the watched files, wherever the round currently stands.
    for changed in [3usize, 0, 4, 3] {
        let before = rig.assets.version(&handles[changed]);
        rig.files
            .insert(&format!("notes/{changed}.txt"), format!("new {before}"));
        let mut updates = 0;
        while rig.assets.version(&handles[changed]) == before {
            rig.assets.update();
            updates += 1;
            assert!(updates <= 7, "file {changed} was never noticed");
        }
        assert_eq!(
            rig.assets.get(&handles[changed]).expect("text").0,
            format!("new {before}")
        );
    }
    // Nothing else was reloaded along the way.
    assert_eq!(rig.assets.version(&handles[1]), 0);
    assert_eq!(rig.assets.version(&handles[2]), 0);
}

/// A loader with a defect: it panics instead of returning an error.
struct Faulty;

impl Asset for Faulty {}

struct FaultyLoader;

impl AssetLoader for FaultyLoader {
    type Asset = Faulty;

    fn extensions(&self) -> &[&str] {
        &["faulty"]
    }

    fn load(&self, _: &[u8], _: &mut LoadContext<'_>) -> Result<Faulty, BoxedError> {
        panic!("a loader defect, raised on purpose by a test");
    }
}

#[test]
fn a_panicking_loader_fails_its_asset_instead_of_hanging_the_rest() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 2,
        ..AssetServerConfig::default()
    });
    rig.assets.register_loader(FaultyLoader);
    rig.files.insert("x.faulty", "");
    rig.files.insert("fine.tex", "ok");

    let broken = rig.assets.load::<Faulty>("x.faulty");
    let mut polls = 0u32;
    while rig.assets.state(&broken).is_loading() {
        rig.assets.update();
        std::thread::yield_now();
        polls += 1;
        assert!(polls < 50_000_000, "the failed load was never reported");
    }
    assert!(matches!(
        rig.assets.state(&broken),
        LoadState::Failed(AssetError::LoaderPanicked { .. })
    ));
    // The lane that ran it carries on, and so does loading.
    let fine = rig.assets.load_sync::<Texture>("fine.tex").expect("fine");
    assert_eq!(rig.assets.get(&fine).expect("texture").pixels, b"ok");
    assert!(rig.assets.is_idle());
}

#[test]
fn changes_are_noticed_without_the_main_thread_touching_a_file() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 2,
        hot_reload: true,
        watch_files_per_update: 2,
        ..AssetServerConfig::default()
    });
    let handles: Vec<Handle<Texture>> = (0..6)
        .map(|index| {
            let path = format!("w/{index}.tex");
            rig.files.insert(&path, "old");
            rig.assets.load::<Texture>(path)
        })
        .collect();
    rig.assets.wait_until_idle();

    for changed in [4usize, 1, 4] {
        let before = rig.assets.version(&handles[changed]);
        rig.files
            .insert(&format!("w/{changed}.tex"), format!("new {before}"));
        // Only update() runs here: the lanes look at the files and reload.
        let mut polls = 0u32;
        while rig.assets.version(&handles[changed]) == before {
            rig.assets.update();
            std::thread::yield_now();
            polls += 1;
            assert!(polls < 50_000_000, "file {changed} was never noticed");
        }
        assert_eq!(
            rig.assets.get(&handles[changed]).expect("texture").pixels,
            format!("new {before}").as_bytes()
        );
    }
    assert_eq!(rig.assets.version(&handles[0]), 0);
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 6 + 3);
}

/// Paths that content must never be able to turn into a file outside its
/// source, or into a device, however they are spelled.
const HOSTILE_PATHS: &[&str] = &[
    "C:/Windows/win.ini",
    "C:\\Windows\\win.ini",
    "c:win.ini",
    "E:outside.txt",
    "E:../outside.txt",
    "/E:outside.txt",
    "sub/E:outside.txt",
    "\\\\?\\C:\\Windows\\win.ini",
    "\\\\.\\C:\\Windows\\win.ini",
    "\\\\.\\NUL",
    "//server/share/file.txt",
    "\\\\server\\share\\file.txt",
    "/etc/passwd",
    "\\etc\\passwd",
    "../outside.txt",
    "..\\outside.txt",
    "sub/../../outside.txt",
    "sub\\..\\..\\outside.txt",
    "..",
    "sub/..",
    "NUL",
    "nul",
    "CON",
    "con.txt",
    "sub/PRN",
    "AUX.h",
    "COM1",
    "lpt9.dat",
    "CONIN$",
    "conout$",
    "inside.txt.",
    "inside.txt ",
    "inside.txt...",
    "inside.txt::$DATA",
    "inside.txt:stream",
    "sub./inside.txt",
    "sub /inside.txt",
    "in\0side.txt",
    "in\nside.txt",
    "in*side.txt",
    "in?side.txt",
    "in<side.txt",
    "in>side.txt",
    "in|side.txt",
    "in\"side.txt",
    "",
    ".",
    "./.",
    "/",
];

#[test]
fn no_spelling_of_a_path_leaves_a_directory_source() {
    let dir = scratch("hostile-paths");
    let root = dir.join("root");
    renew_platform::fs::create_dir_all(&root.join("sub")).expect("folders");
    renew_platform::fs::write(&root.join("inside.txt"), b"INSIDE").expect("write");
    renew_platform::fs::write(&root.join("sub").join("inside.txt"), b"INSIDE").expect("write");
    renew_platform::fs::write(&dir.join("outside.txt"), b"OUTSIDE").expect("write");

    // The working directory's own drive, for drive-relative spellings of
    // a file that certainly exists there and is not under the root.
    let here = std::env::current_dir().expect("working directory");
    let shown = here.to_string_lossy().to_string();
    let mut hostile: Vec<String> = HOSTILE_PATHS
        .iter()
        .map(|path| (*path).to_string())
        .collect();
    if let Some(drive) = shown.chars().next()
        && shown.chars().nth(1) == Some(':')
    {
        hostile.push(format!("{drive}:Cargo.toml"));
        hostile.push(format!("/{drive}:Cargo.toml"));
        hostile.push(format!("sub/{drive}:Cargo.toml"));
        hostile.push(format!("{drive}:src/lib.rs"));
        hostile.push(format!("{drive}:..\\assets\\Cargo.toml"));
    }
    hostile.push(here.join("Cargo.toml").display().to_string());

    let source = DirectorySource::new(&root);
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("loose", "", 0, DirectorySource::new(&root));
    let vfs = assets.vfs();
    let anchor = AssetPath::new("sub/thing.mat");

    for path in &hostile {
        // The source itself refuses every one of them.
        assert!(source.read(path).is_err(), "source read {path:?}");
        assert!(!source.exists(path), "source exists {path:?}");
        assert!(source.stamp(path).is_none(), "source stamp {path:?}");
        assert!(
            source.read_range(path, 0, 16).is_err(),
            "source range {path:?}"
        );
        assert!(sanitize_path(path).is_err(), "sanitize {path:?}");

        // Through the file system and the server, spelled directly or as
        // a reference relative to another asset, nothing outside the root
        // is ever served. (Lexical `..` is folded first and cannot climb
        // above the virtual root, so some spellings name a file inside.)
        for spelled in [path.clone(), anchor.resolve(path).path().to_string()] {
            for bytes in [
                vfs.read(&spelled).ok(),
                vfs.read_range(&spelled, 0, 64).ok(),
            ]
            .into_iter()
            .flatten()
            {
                assert_eq!(bytes, b"INSIDE", "{spelled:?} was served from outside");
            }
            if let Ok(handle) = assets.load_sync::<Text>(spelled.as_str()) {
                let text = assets.get(&handle).expect("text");
                assert_eq!(text.0, "INSIDE", "{spelled:?} was loaded from outside");
            }
        }
    }

    // What is inside is still served, by the same spelling as on disk.
    assert_eq!(source.read("inside.txt").expect("read"), b"INSIDE");
    assert_eq!(source.read("sub/inside.txt").expect("read"), b"INSIDE");
    assert_eq!(vfs.read("sub\\inside.txt").expect("read"), b"INSIDE");
    assert_eq!(vfs.read("/sub/../inside.txt").expect("read"), b"INSIDE");
    let shown = vfs.read("sub/inside.txt:stream").unwrap_err().to_string();
    assert!(shown.contains("inside.txt:stream"), "{shown}");

    // Letter case is exact on every host, so a file is one asset and a
    // file an overlay hides cannot be reached under another spelling.
    assert!(source.read("INSIDE.TXT").is_err());
    assert!(!source.exists("Inside.txt"));
    assert!(!source.exists("SUB/inside.txt"));
    assert!(source.stamp("sub/Inside.txt").is_none());
    let mut layered = Vfs::new();
    layered.mount("base", "", 0, DirectorySource::new(&root));
    layered.mount("patch", "", 1, MemorySource::new());
    assert!(layered.hide("patch", "inside.txt"));
    for spelling in [
        "inside.txt",
        "INSIDE.TXT",
        "Inside.txt",
        "inside.txt.",
        "inside.txt ",
        "inside.txt::$DATA",
        "./inside.txt",
        "sub/../inside.txt",
    ] {
        assert!(
            layered.read(spelling).is_err(),
            "{spelling:?} got past hide"
        );
        assert!(!layered.exists(spelling), "{spelling:?} got past hide");
    }
    assert_eq!(layered.read("sub/inside.txt").expect("read"), b"INSIDE");

    // A deep tree is listed as deep as a served path can reach: a file
    // that can be read is never left out of a listing (or a pack).
    let mut deep = root.join("deep");
    let mut virtual_path = String::from("deep");
    for _ in 0..70 {
        deep.push("d");
        virtual_path.push_str("/d");
    }
    virtual_path.push_str("/far.txt");
    renew_platform::fs::create_dir_all(&deep).expect("deep folders");
    renew_platform::fs::write(&deep.join("far.txt"), b"far").expect("write");
    let listed = source.list().expect("list");
    assert!(listed.contains(&"inside.txt".to_string()));
    assert!(listed.contains(&virtual_path), "{listed:?}");
    assert_eq!(source.read(&virtual_path).expect("read"), b"far");
}

/// Make `link` a link to the folder `target`: a symbolic link where the
/// host allows one, else (on Windows) a junction, which needs no
/// privilege. Returns whether a link was made.
pub(crate) fn link_folder(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(target, link).is_ok();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(target, link).is_ok()
        || std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|done| done.status.success());
    #[cfg(not(any(unix, windows)))]
    let linked = false;
    linked
}

#[test]
fn content_behind_a_directory_link_is_listed_globbed_and_packed() {
    use renew_platform::fs;
    let dir = scratch("links");
    let root = dir.join("root");
    let shared = root.join("shared");
    let library = dir.join("library");
    fs::create_dir_all(&shared.join("deep")).expect("folders");
    fs::create_dir_all(&library).expect("folders");
    fs::write(&root.join("own.txt"), b"OWN").expect("write");
    fs::write(&shared.join("tex.txt"), b"TEX").expect("write");
    fs::write(&shared.join("deep").join("more.txt"), b"MORE").expect("write");
    fs::write(&library.join("far.txt"), b"FAR").expect("write");
    // A link to a folder inside the root, one to a folder outside it,
    // and one from deep inside back up to the root (a loop).
    let linked = link_folder(&shared, &root.join("linked"))
        && link_folder(&library, &root.join("library"))
        && link_folder(&root, &shared.join("deep").join("up"));
    // Windows can always make a junction; elsewhere a host may refuse
    // links altogether, and then there is nothing to test.
    #[cfg(windows)]
    assert!(linked, "a junction could not be made");
    if !linked {
        return;
    }

    let inside = [
        "linked/deep/more.txt",
        "linked/tex.txt",
        "own.txt",
        "shared/deep/more.txt",
        "shared/tex.txt",
    ];
    let source = DirectorySource::new(&root);
    assert_eq!(source.list().expect("list"), inside);
    assert_eq!(source.read("linked/tex.txt").expect("read"), b"TEX");
    assert_eq!(source.read("linked/deep/more.txt").expect("read"), b"MORE");
    // What a link leads to outside the root is neither listed nor read.
    assert_eq!(
        source.read("library/far.txt"),
        Err(SourceError::InvalidPath {
            reason: PathError::OutsideRoot
        })
    );
    assert!(!source.exists("library/far.txt"));
    assert!(source.stamp("library/far.txt").is_none());

    // Globs and glob loads see the same files a read does.
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("loose", "", 0, DirectorySource::new(&root));
    assert_eq!(assets.vfs().glob("**/*.txt").expect("glob"), inside);
    let handles = assets
        .load_glob("linked/**", LoadOptions::default())
        .expect("glob");
    assets.wait_until_idle();
    assert_eq!(handles.len(), 2);
    assert!(
        handles
            .iter()
            .all(|handle| assets.state(handle).is_loaded())
    );

    // A pack holds everything the loose tree serves, links included, and
    // nothing it refuses.
    let pack =
        PackSource::from_bytes(pack_directory(&root, &PackOptions::default()).expect("pack"))
            .expect("source");
    let mut packed = pack.list().expect("list");
    packed.sort_unstable();
    assert_eq!(packed, inside);
    assert_eq!(pack.read("linked/tex.txt").expect("read"), b"TEX");

    // A development tree that links a shared folder in from elsewhere can
    // say so; then that content is served and packed too.
    let open = DirectorySource::new(&root).follow_links_out_of_root(true);
    let mut with_library = inside.map(str::to_string).to_vec();
    with_library.insert(0, "library/far.txt".to_string());
    assert_eq!(open.list().expect("list"), with_library);
    assert_eq!(open.read("library/far.txt").expect("read"), b"FAR");
}

#[test]
fn a_pack_written_inside_its_own_root_leaves_itself_out() {
    let dir = scratch("pack-inside-root");
    renew_platform::fs::write(&dir.join("a.txt"), b"a").expect("write");
    let out = dir.join("game.pack");
    for _ in 0..2 {
        pack_directory_to_file(&dir, &PackOptions::default(), &out).expect("pack");
        let pack = PackSource::open(&out).expect("open");
        assert_eq!(pack.list().expect("list"), ["a.txt"]);
    }
}

/// An asset whose value, when it is dropped, asks for another asset —
/// standing in for any other thread that requests while the server is
/// in the middle of applying results.
struct Trigger {
    requester: AssetRequester,
    wants: &'static str,
    got: Arc<Mutex<Vec<Handle<Text>>>>,
}

impl Asset for Trigger {}

impl Drop for Trigger {
    fn drop(&mut self) {
        let handle = self.requester.load::<Text>(self.wants);
        lock(&self.got).push(handle);
    }
}

struct TriggerLoader {
    requester: AssetRequester,
    got: Arc<Mutex<Vec<Handle<Text>>>>,
}

impl AssetLoader for TriggerLoader {
    type Asset = Trigger;

    fn extensions(&self) -> &[&str] {
        &["trig"]
    }

    fn load(&self, _: &[u8], _: &mut LoadContext<'_>) -> Result<Trigger, BoxedError> {
        Ok(Trigger {
            requester: self.requester.clone(),
            wants: "a.txt",
            got: Arc::clone(&self.got),
        })
    }
}

#[test]
fn a_request_that_lands_while_results_are_applied_still_loads() {
    let mut rig = inline();
    let got = Arc::new(Mutex::new(Vec::new()));
    rig.assets.register_loader(TriggerLoader {
        requester: rig.assets.requester(),
        got: Arc::clone(&got),
    });
    rig.files.insert("a.txt", "wanted after all");
    rig.files.insert("b.trig", "");
    rig.files.insert("x.tex", "x");
    rig.files.insert("y.tex", "y");
    // Loaded at the normal priority (not with `load_sync`, whose urgency
    // its reload would inherit), so that the reload below queues behind
    // the load of a.txt and their results come back in that order.
    let trigger = rig.assets.load::<Trigger>("b.trig");
    let x = rig.assets.load::<Texture>("x.tex");
    let y = rig.assets.load::<Texture>("y.tex");
    rig.assets.wait_until_idle();
    assert!(rig.assets.get(&trigger).is_some());

    // a.txt is asked for and dropped before its load starts, and a reload
    // of b.trig is queued behind it. The next update runs both: a.txt
    // comes back cancelled (nobody wanted it), b.trig with a new value.
    // Two other handles are released ahead of a.txt's, so however the
    // update interleaves releases with results, the old b.trig value is
    // dropped — and asks for a.txt again — after a.txt's cancelled result
    // was applied and before a.txt's slot is released.
    drop(x);
    drop(y);
    drop(rig.assets.load::<Text>("a.txt"));
    assert_eq!(rig.assets.reload("b.trig"), 1);
    rig.assets.update();
    let wanted = lock(&got).pop().expect("the old value asked for a.txt");
    assert_eq!(rig.assets.stranded(), Vec::<String>::new());
    for _ in 0..4 {
        rig.assets.update();
    }
    assert_eq!(
        rig.assets.get(&wanted).map(|text| text.0.as_str()),
        Some("wanted after all")
    );
    drop(trigger);
}

#[test]
fn a_cancelled_asset_loads_when_it_is_asked_for_again() {
    let mut rig = inline();
    rig.files.insert("shared.tex", "pixels");
    rig.files.insert("other.tex", "pixels");

    // Backing out of one group and into another that shares an asset.
    let first = rig.assets.create_group();
    let abandoned = rig
        .assets
        .load_with::<Texture>("shared.tex", LoadOptions::in_group(first));
    rig.assets.cancel_group(first);
    rig.assets.release_group(first);
    drop(abandoned);
    let second = rig.assets.create_group();
    let wanted = rig
        .assets
        .load_with::<Texture>("shared.tex", LoadOptions::in_group(second));
    rig.assets.wait_until_idle();
    assert!(rig.assets.state(&wanted).is_loaded());
    assert_eq!(
        rig.assets.group_progress(second),
        LoadProgress {
            total: 1,
            loaded: 1,
            failed: 0
        }
    );

    // A cancelled asset whose handle is kept is retried by `reload`.
    let kept = rig.assets.load::<Texture>("other.tex");
    rig.assets.cancel(&kept);
    assert!(matches!(
        rig.assets.state(&kept),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));
    assert_eq!(rig.assets.reload("other.tex"), 1);
    rig.assets.wait_until_idle();
    assert!(rig.assets.state(&kept).is_loaded());
    assert_eq!(rig.assets.stranded(), Vec::<String>::new());
}

#[test]
fn asking_again_at_a_higher_priority_moves_a_queued_load_forward() {
    let mut rig = rig(AssetServerConfig {
        inline_loads_per_update: 1,
        ..AssetServerConfig::inline()
    });
    for name in ["a", "b", "c", "d"] {
        rig.files.insert(&format!("{name}.tex"), name);
    }
    let low = LoadOptions::priority(Priority::LOW);
    let _a = rig.assets.load_with::<Texture>("a.tex", low);
    let _b = rig.assets.load_with::<Texture>("b.tex", low);
    let _c = rig.assets.load_with::<Texture>("c.tex", low);
    let _d = rig.assets.load_with::<Texture>("d.tex", low);

    // The same asset asked for again, urgently, jumps the queue.
    let _urgent = rig
        .assets
        .load_with::<Texture>("c.tex", LoadOptions::priority(Priority::CRITICAL));
    rig.assets.update();
    assert_eq!(*lock(&rig.textures.order), ["c.tex"]);

    // A blocking load of something already queued runs it next, not
    // after everything queued ahead of it.
    rig.assets.load_sync::<Texture>("d.tex").expect("d");
    assert_eq!(*lock(&rig.textures.order), ["c.tex", "d.tex"]);
    rig.assets.wait_until_idle();
    assert_eq!(
        *lock(&rig.textures.order),
        ["c.tex", "d.tex", "a.tex", "b.tex"]
    );

    // A blocking load of an asset that is already loaded, while one of
    // its dependencies is still queued behind other work, runs that
    // dependency next: the call returns after one load, not the queue.
    let mut rig = rig_one_load_per_update();
    rig.files.insert("m.mat", "t.tex");
    for name in ["t", "e", "f"] {
        rig.files.insert(&format!("{name}.tex"), name);
    }
    let material = rig
        .assets
        .load_with::<Material>("m.mat", LoadOptions::priority(Priority::LOW));
    rig.assets.update();
    assert!(rig.assets.state(&material).is_loaded());
    assert!(
        lock(&rig.textures.order).is_empty(),
        "t.tex is still queued"
    );
    let _e = rig.assets.load::<Texture>("e.tex");
    let _f = rig.assets.load::<Texture>("f.tex");
    rig.assets.load_sync::<Material>("m.mat").expect("material");
    assert_eq!(*lock(&rig.textures.order), ["t.tex"]);
}

/// An inline server that runs one load per update.
fn rig_one_load_per_update() -> Rig {
    rig(AssetServerConfig {
        inline_loads_per_update: 1,
        ..AssetServerConfig::inline()
    })
}

#[test]
fn lanes_survive_panicking_loaders_and_a_panicked_file_can_be_reloaded() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 2,
        ..AssetServerConfig::default()
    });
    rig.assets.register_loader(FaultyLoader);
    for index in 0..6 {
        rig.files.insert(&format!("x{index}.faulty"), "");
    }
    rig.files.insert("fine.tex", "ok");
    let broken: Vec<Handle<Faulty>> = (0..6)
        .map(|index| rig.assets.load::<Faulty>(format!("x{index}.faulty")))
        .collect();
    // More panics than there are lanes; only update() runs here.
    let poll = |rig: &mut Rig, done: &dyn Fn(&AssetServer) -> bool| {
        let mut polls = 0u32;
        while !done(&rig.assets) {
            rig.assets.update();
            std::thread::yield_now();
            polls += 1;
            assert!(polls < 50_000_000, "the lanes stopped loading");
        }
    };
    poll(&mut rig, &|assets| {
        broken.iter().all(|handle| assets.state(handle).is_failed())
    });
    let fine = rig.assets.load::<Texture>("fine.tex");
    poll(&mut rig, &|assets| assets.state(&fine).is_loaded());

    // The panicked load is on record, so the file can be tried again.
    assert_eq!(rig.assets.reload("x0.faulty"), 1);
    poll(&mut rig, &|assets| assets.is_idle());
    assert!(matches!(
        rig.assets.state(&broken[0]),
        LoadState::Failed(AssetError::LoaderPanicked { .. })
    ));
}

/// What a path in the state-machine stress test is expected to become.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fate {
    Loads,
    Panics,
    LacksLabel,
}

/// Request `path` as the type its extension implies.
fn request_any(assets: &mut AssetServer, path: &str, priority: Priority) -> UntypedHandle {
    let options = LoadOptions::priority(priority);
    if path.contains('#') {
        assets.load_with::<Mesh>(path, options).untyped()
    } else if path.ends_with("mat") {
        assets.load_with::<Material>(path, options).untyped()
    } else if path.ends_with("model") {
        assets.load_with::<Model>(path, options).untyped()
    } else if path.ends_with("faulty") {
        assets.load_with::<Faulty>(path, options).untyped()
    } else if path.ends_with("trig") {
        assets.load_with::<Trigger>(path, options).untyped()
    } else if path.ends_with("txt") {
        assets.load_with::<Text>(path, options).untyped()
    } else {
        assets.load_with::<Texture>(path, options).untyped()
    }
}

/// The load state machine under a seeded storm of everything that moves
/// a slot: requests, repeated requests at other priorities, drops,
/// cancellations, group cancellations, reloads, edits, blocking loads,
/// loaders that panic, and requests made from inside the server's own
/// apply step. After every update no wanted slot may be left waiting
/// without a load behind it, and at the end every path, asked for once
/// more, must be `Loaded` or `Failed` — and `Loaded` if the file is good.
#[test]
fn every_requested_asset_ends_loaded_or_failed() {
    for (seed, threads) in [(11u64, 0usize), (12, 1), (13, 3), (14, 3)] {
        let mut rig = rig(AssetServerConfig {
            background_threads: threads,
            inline_loads_per_update: 2,
            hot_reload: seed % 2 == 0,
            ..AssetServerConfig::default()
        });
        let got = Arc::new(Mutex::new(Vec::new()));
        rig.assets.register_loader(FaultyLoader);
        rig.assets.register_loader(TriggerLoader {
            requester: rig.assets.requester(),
            got: Arc::clone(&got),
        });
        let paths = storm_files(&rig.files);

        let mut held: Vec<(usize, UntypedHandle)> = Vec::new();
        let mut group = rig.assets.create_group();
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = |bound: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            usize::try_from(random % bound as u64).expect("small")
        };
        for step in 0..2500 {
            let which = next(paths.len());
            let priority = Priority(i32::try_from(next(5)).expect("small") * 50 - 100);
            match next(14) {
                0..=3 => {
                    let handle = request_any(&mut rig.assets, &paths[which].0, priority);
                    held.push((which, handle));
                }
                4 | 5 if !held.is_empty() => {
                    held.swap_remove(next(held.len()));
                }
                6 if !held.is_empty() => {
                    let id = held[next(held.len())].1.id();
                    rig.assets.cancel(id);
                }
                7 if !held.is_empty() => {
                    // Ask again for something already held, cancelled or not.
                    let again = held[next(held.len())].0;
                    let handle = request_any(&mut rig.assets, &paths[again].0, priority);
                    held.push((again, handle));
                }
                8 => {
                    rig.assets
                        .reload(paths[which].0.split('#').next().expect("a path"));
                }
                9 => {
                    rig.files
                        .insert(&format!("t/{}.tex", next(8)), vec![2u8; 30 + step % 20]);
                }
                10 if !held.is_empty() => {
                    let id = held[next(held.len())].1.id();
                    rig.assets.set_priority(id, priority);
                }
                11 if paths[which].1 == Fate::Loads && !paths[which].0.contains('#') => {
                    let sync = rig
                        .assets
                        .load_sync::<Texture>(format!("t/{}.tex", next(8)));
                    assert!(sync.is_ok(), "seed {seed}: {:?}", sync.err());
                }
                12 => {
                    let handle = request_any(&mut rig.assets, &paths[which].0, priority);
                    rig.assets.add_to_group(group, handle);
                }
                13 => {
                    rig.assets.cancel_group(group);
                    rig.assets.release_group(group);
                    group = rig.assets.create_group();
                }
                _ => {}
            }
            if step % 2 == 0 {
                rig.assets.update();
                assert_eq!(
                    rig.assets.stranded(),
                    Vec::<String>::new(),
                    "seed {seed}, step {step}"
                );
            }
        }

        assert_every_path_settles(&mut rig, &paths, &held, &got, seed);
        lock(&got).clear();
    }
}

/// A file loaded directly by another; it refers to a sub-asset it never
/// emits.
struct Inner {
    ghost: Handle<Mesh>,
}

impl Asset for Inner {}

struct InnerLoader;

impl AssetLoader for InnerLoader {
    type Asset = Inner;

    fn extensions(&self) -> &[&str] {
        &["inner"]
    }

    fn load(&self, _: &[u8], ctx: &mut LoadContext<'_>) -> Result<Inner, BoxedError> {
        ctx.add_labeled("real", Mesh { vertices: 3 });
        Ok(Inner {
            ghost: ctx.labeled_handle("ghost"),
        })
    }
}

struct Outer {
    inner: Inner,
}

impl Asset for Outer {}

struct OuterLoader;

impl AssetLoader for OuterLoader {
    type Asset = Outer;

    fn extensions(&self) -> &[&str] {
        &["outer"]
    }

    fn load(&self, _: &[u8], ctx: &mut LoadContext<'_>) -> Result<Outer, BoxedError> {
        Ok(Outer {
            inner: ctx.load_direct("x.inner")?,
        })
    }
}

#[test]
fn a_label_promised_inside_a_direct_load_settles_with_the_outer_file() {
    let mut rig = inline();
    rig.assets.register_loader(InnerLoader);
    rig.assets.register_loader(OuterLoader);
    rig.files.insert("x.inner", "");
    rig.files.insert("y.outer", "");
    let outer = rig.assets.load::<Outer>("y.outer");
    rig.assets.wait_until_idle();
    let ghost = rig.assets.get(&outer).expect("outer").inner.ghost.clone();
    assert!(matches!(
        rig.assets.state(&ghost),
        LoadState::Failed(AssetError::MissingLabel { .. })
    ));
    // The label that was emitted is there, under the inner file's name.
    let real = rig.assets.load::<Mesh>("x.inner#real");
    assert_eq!(rig.assets.get(&real).expect("mesh").vertices, 3);
    assert_eq!(rig.assets.stranded(), Vec::<String>::new());
}

#[test]
fn a_late_sub_asset_request_neither_hides_an_edit_nor_reruns_the_loader() {
    let mut rig = inline();
    rig.files.insert("a.model", "body 1\n");
    let only_body = rig.assets.load_sync::<Mesh>("a.model#body").expect("body");
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 1);

    // A label the file is known not to hold is refused without a load,
    // however often it is asked for.
    for _ in 0..3 {
        let ghost = rig.assets.load::<Mesh>("a.model#extra");
        rig.assets.wait_until_idle();
        assert!(matches!(
            rig.assets.state(&ghost),
            LoadState::Failed(AssetError::MissingLabel { .. })
        ));
    }
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 1);

    // The file is edited; then its root is asked for, which loads the
    // file afresh for that one waiting slot. The newer content must not
    // be recorded as what the old sub-asset was made from: the edit is
    // still noticed, and everything from the file is brought up to date.
    rig.files.insert("a.model", "body 2\nextra 9\n");
    let extra = rig.assets.load::<Mesh>("a.model#extra");
    let root = rig.assets.load::<Model>("a.model");
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&root).expect("root").meshes.len(), 2);
    assert_eq!(rig.assets.get(&only_body).expect("body").vertices, 2);
    assert_eq!(rig.assets.get(&extra).expect("extra").vertices, 9);
    assert_eq!(
        rig.assets.check_for_changes(),
        0,
        "nothing is left unnoticed"
    );
}

#[test]
fn work_per_update_can_be_bounded_and_typed_iteration_sees_one_type() {
    let mut rig = rig(AssetServerConfig {
        inline_loads_per_update: 100,
        max_applies_per_update: 3,
        ..AssetServerConfig::inline()
    });
    let handles: Vec<Handle<Texture>> = (0..10)
        .map(|index| {
            let path = format!("many/{index}.tex");
            rig.files.insert(&path, "p");
            rig.assets.load::<Texture>(path)
        })
        .collect();
    rig.files.insert("one.txt", "t");
    let text = rig.assets.load::<Text>("one.txt");

    // Everything is loaded by the first update, but only three results
    // are applied per call; the rest wait their turn.
    rig.assets.update();
    assert_eq!(rig.assets.iter::<Texture>().count(), 3);
    assert!(!rig.assets.is_idle());
    rig.assets.update();
    assert_eq!(rig.assets.iter::<Texture>().count(), 6);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.iter::<Texture>().count(), 10);
    assert_eq!(rig.assets.iter::<Text>().count(), 1);
    assert_eq!(rig.assets.iter::<Mesh>().count(), 0);

    // Unloading is bounded the same way.
    drop(handles);
    rig.assets.update();
    assert_eq!(rig.assets.iter::<Texture>().count(), 7);
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.iter::<Texture>().count(), 0);
    assert!(rig.assets.get(&text).is_some());

    // A progress value built by hand cannot underflow.
    let odd = LoadProgress {
        total: 0,
        loaded: 2,
        failed: 5,
    };
    assert_eq!(odd.pending(), 0);
    assert!(odd.is_done());
    // Nor overflow, however large the counts.
    let odd = LoadProgress {
        total: 3,
        loaded: usize::MAX,
        failed: 1,
    };
    assert!((odd.fraction() - 1.0).abs() < f32::EPSILON);
}

#[test]
fn a_file_named_with_a_hash_sign_is_found_by_a_glob_and_loaded() {
    let mut rig = inline();
    rig.files.insert("notes#1.txt", "odd name");
    rig.files.insert("notes", "wrong file");
    let found = rig
        .assets
        .load_glob("notes#*.txt", LoadOptions::default())
        .expect("glob");
    rig.assets.wait_until_idle();
    assert_eq!(found.len(), 1);
    let handle = rig.assets.load::<Text>(AssetPath::from_file("notes#1.txt"));
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.get(&handle).expect("text").0, "odd name");
    assert_eq!(
        rig.assets.path_of(&found[0]).expect("path").path(),
        "notes#1.txt"
    );
}

#[test]
fn many_paths_are_hidden_in_one_step_and_packs_are_ranged_without_decoding() {
    let base = MemorySource::new();
    for index in 0..2_000 {
        base.insert(&format!("old/{index}.bin"), "x");
    }
    base.insert("kept.bin", "kept");
    let assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("base", "", 0, base);
    assets.mount("patch", "", 1, MemorySource::new());
    let snapshot = assets.vfs();
    assert!(assets.hide_all("patch", (0..2_000).map(|index| format!("old/{index}.bin"))));
    assert_eq!(assets.vfs().list(""), ["kept.bin"]);
    assert_eq!(
        snapshot.list("").len(),
        2_001,
        "an older snapshot is untouched"
    );

    // Ranges of a pack held in memory: a stored entry is sliced, a
    // compressed one decoded once however many ranges are read.
    let files = MemorySource::new();
    files.insert(
        "track.ogg",
        (0..=255u8).cycle().take(10_000).collect::<Vec<u8>>(),
    );
    files.insert("mask.bin", vec![0u8; 10_000]);
    let options = PackOptions {
        codec: Some(&RleCodec),
        stored_extensions: &["ogg"],
        ..PackOptions::default()
    };
    let pack = PackSource::from_bytes(pack_source(&files, &options).expect("pack"))
        .expect("source")
        .with_codec(Arc::new(RleCodec));
    assert_eq!(
        pack.read_range("track.ogg", 256, 4).expect("range"),
        [0, 1, 2, 3]
    );
    assert_eq!(
        pack.read_range("track.ogg", 9_998, 64).expect("range"),
        [14, 15]
    );
    for offset in (0..10_000).step_by(1_000) {
        assert_eq!(
            pack.read_range("mask.bin", offset, 8).expect("range"),
            [0u8; 8]
        );
    }
    assert_eq!(
        pack.read_range("mask.bin", 10_000, 8).expect("range"),
        [0u8; 0]
    );
    assert!(pack.read_range("C:mask.bin", 0, 8).is_err());

    // A pack cannot be built from, or serve, a name the path gate refuses.
    let mut unsafe_names = renew_asset::IndexedPackBuilder::new();
    unsafe_names
        .insert("C:/Windows/win.ini", b"x")
        .expect("insert");
    unsafe_names.insert("../up.txt", b"x").expect("insert");
    unsafe_names.insert("fine.txt", b"fine").expect("insert");
    let hostile = PackSource::from_bytes(unsafe_names.finish().expect("finish")).expect("source");
    assert_eq!(hostile.list().expect("list"), ["fine.txt"]);
    assert!(hostile.read("C:/Windows/win.ini").is_err());
    assert!(!hostile.exists("../up.txt"));
    assert_eq!(hostile.read("fine.txt").expect("read"), b"fine");
}

/// A loader that works until it is told to stop.
struct Patient;

impl Asset for Patient {}

#[derive(Clone, Default)]
struct PatientLoader {
    started: Arc<AtomicUsize>,
    stopped_early: Arc<AtomicUsize>,
}

impl AssetLoader for PatientLoader {
    type Asset = Patient;

    fn extensions(&self) -> &[&str] {
        &["patient"]
    }

    fn load(&self, _: &[u8], ctx: &mut LoadContext<'_>) -> Result<Patient, BoxedError> {
        self.started.fetch_add(1, Ordering::Relaxed);
        for _ in 0..2_000_000_000u64 {
            if ctx.is_cancelled() {
                self.stopped_early.fetch_add(1, Ordering::Relaxed);
                return Err("told to stop".into());
            }
            std::thread::yield_now();
        }
        Ok(Patient)
    }
}

#[test]
fn dropping_the_server_tells_running_loaders_to_stop() {
    let rig = rig(AssetServerConfig {
        background_threads: 1,
        ..AssetServerConfig::default()
    });
    let loader = PatientLoader::default();
    rig.assets.register_loader(loader.clone());
    rig.files.insert("slow.patient", "");
    let handle = rig.assets.load::<Patient>("slow.patient");
    while loader.started.load(Ordering::Relaxed) == 0 {
        std::thread::yield_now();
    }
    // Without the signal this drop would wait out the whole loop.
    drop(rig);
    assert_eq!(loader.stopped_early.load(Ordering::Relaxed), 1);
    drop(handle);
}

/// The end of the state-machine storm: whatever is held settles, and
/// every path asked for once more ends where its file says it should.
fn assert_every_path_settles(
    rig: &mut Rig,
    paths: &[(String, Fate)],
    held: &[(usize, UntypedHandle)],
    got: &Arc<Mutex<Vec<Handle<Text>>>>,
    seed: u64,
) {
    // Whatever is still held settles, and nothing is left stranded.
    rig.assets.wait_until_idle();
    rig.assets.update();
    rig.assets.wait_until_idle();
    for (which, handle) in held {
        assert!(
            !rig.assets.state(handle).is_loading(),
            "seed {seed}: {} never settled",
            paths[*which].0
        );
    }
    for handle in lock(got).iter() {
        assert!(!rig.assets.state(handle).is_loading(), "seed {seed}");
    }
    assert_eq!(rig.assets.stranded(), Vec::<String>::new(), "seed {seed}");

    // Asked for once more, every path ends where its file says.
    let finals: Vec<UntypedHandle> = paths
        .iter()
        .map(|(path, _)| request_any(&mut rig.assets, path, Priority::NORMAL))
        .collect();
    rig.assets.wait_until_idle();
    for ((path, fate), handle) in paths.iter().zip(&finals) {
        let state = rig.assets.state(handle);
        match fate {
            Fate::Loads => assert!(state.is_loaded(), "seed {seed}: {path} is {state:?}"),
            Fate::Panics => assert!(
                matches!(state, LoadState::Failed(AssetError::LoaderPanicked { .. })),
                "seed {seed}: {path} is {state:?}"
            ),
            Fate::LacksLabel => assert!(
                matches!(state, LoadState::Failed(AssetError::MissingLabel { .. })),
                "seed {seed}: {path} is {state:?}"
            ),
        }
    }
}

/// The files the state-machine storm works with, and what each path
/// should end as.
fn storm_files(files: &MemorySource) -> Vec<(String, Fate)> {
    let mut paths: Vec<(String, Fate)> = vec![("a.txt".to_string(), Fate::Loads)];
    files.insert("a.txt", "text");
    for index in 0..8 {
        files.insert(&format!("t/{index}.tex"), vec![1u8; 40]);
        files.insert(&format!("m/{index}.mat"), format!("../t/{}.tex", index % 3));
        paths.push((format!("t/{index}.tex"), Fate::Loads));
        paths.push((format!("m/{index}.mat"), Fate::Loads));
    }
    for index in 0..4 {
        files.insert(&format!("o/{index}.model"), "a 1\nb 2\n");
        files.insert(&format!("x/{index}.faulty"), "");
        files.insert(&format!("g/{index}.trig"), "");
        paths.push((format!("o/{index}.model"), Fate::Loads));
        paths.push((format!("o/{index}.model#b"), Fate::Loads));
        paths.push((format!("o/{index}.model#zz"), Fate::LacksLabel));
        paths.push((format!("x/{index}.faulty"), Fate::Panics));
        paths.push((format!("g/{index}.trig"), Fate::Loads));
    }
    paths
}

#[test]
fn extreme_configuration_values_are_survivable() {
    let mut rig = rig(AssetServerConfig {
        background_threads: usize::MAX,
        inline_loads_per_update: usize::MAX,
        memory_budget: Some(0),
        hot_reload: true,
        watch_files_per_update: usize::MAX,
        reload_handle_dependents: true,
        unload_delay_updates: u32::MAX,
        max_applies_per_update: usize::MAX,
    });
    rig.files.insert("m.mat", "t.tex");
    rig.files.insert("t.tex", "pixels");
    let material = rig.assets.load_sync::<Material>("m.mat").expect("material");
    for _ in 0..8 {
        rig.assets.update();
    }
    // Eight updates usually see the background half finish, but nothing
    // promises it on a slow runner; the claims below are about the state
    // once the loads are done.
    rig.assets.wait_until_idle();
    assert!(rig.assets.is_loaded_with_dependencies(&material));
    assert_eq!(rig.assets.stats().running, 0);
    rig.assets.set_priority(
        HandleId {
            index: u32::MAX,
            generation: u32::MAX,
        },
        Priority(i32::MIN),
    );
    rig.assets.cancel(HandleId {
        index: u32::MAX,
        generation: 0,
    });
    assert!(
        rig.assets
            .get_by_id::<Texture>(HandleId {
                index: u32::MAX,
                generation: 0
            })
            .is_none()
    );

    let mut none = rig_with_zero_everything();
    let handle = none.assets.load::<Texture>("t.tex");
    for _ in 0..8 {
        none.assets.update();
    }
    // Nothing is loaded per update, but a blocking call still gets there.
    assert!(none.assets.state(&handle).is_loading());
    none.assets.wait_until_idle();
    assert!(none.assets.state(&handle).is_loaded());
}

/// A server whose every count is zero.
fn rig_with_zero_everything() -> Rig {
    let rig = rig(AssetServerConfig {
        background_threads: 0,
        inline_loads_per_update: 0,
        memory_budget: None,
        hot_reload: true,
        watch_files_per_update: 0,
        reload_handle_dependents: false,
        unload_delay_updates: 0,
        max_applies_per_update: 0,
    });
    rig.files.insert("t.tex", "pixels");
    rig
}

/// Requests into a group and loads of many small files, for measuring
/// from outside (`RENEW_ASSETS_BULK=40000`); does nothing when unset.
#[test]
fn bulk_requests_stay_close_to_linear() {
    let Some(count) = std::env::var("RENEW_ASSETS_BULK")
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
    else {
        return;
    };
    let mut rig = rig(AssetServerConfig {
        inline_loads_per_update: usize::MAX,
        ..AssetServerConfig::inline()
    });
    for index in 0..count {
        rig.files.insert(&format!("bulk/{index}.tex"), "x");
    }
    let group = rig.assets.create_group();
    let handles: Vec<Handle<Texture>> = (0..count)
        .map(|index| {
            rig.assets
                .load_with::<Texture>(format!("bulk/{index}.tex"), LoadOptions::in_group(group))
        })
        .collect();
    // Asking again, at another priority, re-queues every one of them.
    for (index, first) in handles.iter().enumerate() {
        let again = rig.assets.load_with::<Texture>(
            format!("bulk/{index}.tex"),
            LoadOptions::priority(Priority::HIGH),
        );
        assert_eq!(again.id(), first.id());
    }
    rig.assets.wait_until_idle();
    assert_eq!(rig.assets.group_progress(group).loaded, count);
}

/// Reads the file its content names with `ctx.read` and the first three
/// bytes of it with `ctx.read_range`.
struct Pair(Vec<u8>, Vec<u8>);

impl Asset for Pair {}

struct PairLoader;

impl AssetLoader for PairLoader {
    type Asset = Pair;

    fn extensions(&self) -> &[&str] {
        &["pair"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Pair, BoxedError> {
        let name = core::str::from_utf8(bytes)?.trim().to_string();
        Ok(Pair(ctx.read(&name)?, ctx.read_range(&name, 0, 3)?))
    }
}

#[test]
fn a_hash_sign_in_a_file_read_is_part_of_the_name() {
    let mut rig = inline();
    rig.assets.register_loader(PairLoader);
    rig.files.insert("notes#1.txt", "odd");
    rig.files.insert("notes", "wrong");
    rig.files.insert("x.inc", "notes#1.txt");
    rig.files.insert("y.pair", "notes#1.txt");
    rig.files.insert("z.atlas", "a.tex#x");
    rig.files.insert("a.tex", "pixels");

    // `read_relative`, `read` and `read_range` take the name whole.
    let composite = rig
        .assets
        .load_sync::<Composite>("x.inc")
        .expect("composite");
    assert_eq!(rig.assets.get(&composite).expect("value").0, "ODD");
    let pair = rig.assets.load_sync::<Pair>("y.pair").expect("pair");
    let value = rig.assets.get(&pair).expect("value");
    assert_eq!(
        (value.0.as_slice(), value.1.as_slice()),
        (&b"odd"[..], &b"odd"[..])
    );

    // `reload` names a file the same way: the readers of `notes#1.txt`
    // reload, and `notes` is read by nobody.
    assert_eq!(rig.assets.reload("notes#1.txt"), 2);
    assert_eq!(rig.assets.reload("notes"), 0);
    rig.assets.wait_until_idle();

    // A direct load refuses a label rather than load the file without it.
    let atlas = rig.assets.load_sync::<Atlas>("z.atlas");
    let Err(refused) = atlas else {
        panic!("a labelled direct load was not refused");
    };
    let shown = refused.to_string();
    assert!(
        shown.contains("a.tex#x") && shown.contains("sub-asset"),
        "{shown}"
    );
}

#[test]
fn a_label_of_another_type_and_handle_for_start_nothing() {
    let mut rig = inline();
    rig.files.insert("a.model", "body 1\n");
    let model = rig.assets.load_sync::<Model>("a.model").expect("model");

    // `body` is a mesh: asked for as a texture it is the wrong type, not
    // a missing label, and the file is not loaded again to say so.
    let wrong = rig.assets.load::<Texture>("a.model#body");
    rig.assets.wait_until_idle();
    assert!(
        matches!(
            rig.assets.state(&wrong),
            LoadState::Failed(AssetError::WrongType { .. })
        ),
        "{:?}",
        rig.assets.state(&wrong)
    );
    assert_eq!(rig.models.runs.load(Ordering::Relaxed), 1);

    // `handle_for` hands out what exists and never loads, not even an
    // asset whose load was cancelled.
    rig.files.insert("c.tex", "pixels");
    let cancelled = rig.assets.load::<Texture>("c.tex");
    rig.assets.cancel(&cancelled);
    let found = rig.assets.handle_for::<Texture>("c.tex").expect("known");
    for _ in 0..3 {
        rig.assets.update();
    }
    assert!(matches!(
        rig.assets.state(&found),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 0);
    assert!(rig.assets.handle_for::<Texture>("absent.tex").is_none());
    assert_eq!(
        rig.assets.handle_for::<Model>("a.model").map(|h| h.id()),
        Some(model.id())
    );
    assert_eq!(rig.assets.stranded(), Vec::<String>::new());
}

/// A loader that holds its lane until it is let go.
#[derive(Clone, Default)]
struct GateLoader {
    started: Arc<AtomicUsize>,
    open: Arc<core::sync::atomic::AtomicBool>,
}

impl AssetLoader for GateLoader {
    type Asset = Patient;

    fn extensions(&self) -> &[&str] {
        &["gate"]
    }

    fn load(&self, _: &[u8], ctx: &mut LoadContext<'_>) -> Result<Patient, BoxedError> {
        self.started.fetch_add(1, Ordering::Relaxed);
        for _ in 0..2_000_000_000u64 {
            if self.open.load(Ordering::Relaxed) || ctx.is_cancelled() {
                break;
            }
            std::thread::yield_now();
        }
        Ok(Patient)
    }
}

#[test]
fn reload_retries_an_asset_whose_cancelled_load_read_nothing() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 1,
        ..AssetServerConfig::default()
    });
    let gate = GateLoader::default();
    rig.assets.register_loader(gate.clone());
    rig.files.insert("g.gate", "");
    rig.files.insert("x.tex", "pixels");

    // The one lane is held while x.tex is asked for and dropped; let go,
    // it takes x.tex up unwanted, so that load comes back cancelled
    // without reading anything.
    let _held = rig.assets.load::<Patient>("g.gate");
    while gate.started.load(Ordering::Relaxed) == 0 {
        std::thread::yield_now();
    }
    drop(rig.assets.load::<Texture>("x.tex"));
    gate.open.store(true, Ordering::Relaxed);
    loop {
        let stats = rig.assets.stats();
        if stats.queued == 0 && stats.running == 0 {
            break;
        }
        std::thread::yield_now();
    }
    // Before that result is applied, x.tex is asked for again and the
    // request is cancelled.
    let again = rig.assets.load::<Texture>("x.tex");
    rig.assets.cancel(&again);
    for _ in 0..4 {
        rig.assets.update();
    }
    assert!(matches!(
        rig.assets.state(&again),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));
    assert_eq!(rig.textures.runs.load(Ordering::Relaxed), 0);
    assert_eq!(rig.assets.reload("x.tex"), 1);
    rig.assets.wait_until_idle();
    assert!(rig.assets.state(&again).is_loaded());
}

/// Waiting for idle while a lane is still loading sleeps until that lane
/// reports, then applies what it brought: it neither returns early with
/// the load unfinished nor spins taking work the lane already holds.
#[test]
fn waiting_for_idle_sleeps_until_a_running_lane_reports() {
    let mut rig = rig(AssetServerConfig {
        background_threads: 1,
        ..AssetServerConfig::default()
    });
    let gate = GateLoader::default();
    rig.assets.register_loader(gate.clone());
    rig.files.insert("g.gate", "");

    let held = rig.assets.load::<Patient>("g.gate");
    while gate.started.load(Ordering::Relaxed) == 0 {
        std::thread::yield_now();
    }
    // The lane holds the only load, so nothing is queued and no result is
    // in: the wait below has nothing to do but sleep until the lane is let
    // go, a moment after it has begun.
    let opener = gate.clone();
    let release = renew_platform::thread::spawn_named("gate-opener", move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        opener.open.store(true, Ordering::Relaxed);
    })
    .expect("a thread to open the gate");
    rig.assets.wait_until_idle();
    assert!(
        gate.open.load(Ordering::Relaxed),
        "returned before the lane was let go"
    );
    assert!(rig.assets.state(&held).is_loaded());
    assert_eq!(gate.started.load(Ordering::Relaxed), 1, "loaded once");
    let stats = rig.assets.stats();
    assert_eq!((stats.queued, stats.running), (0, 0));
    release.join().expect("the opener ends");
}

#[test]
fn unloads_take_turns_with_loads_under_an_apply_limit() {
    let mut rig = rig(AssetServerConfig {
        inline_loads_per_update: 100,
        max_applies_per_update: 3,
        unload_delay_updates: 1,
        ..AssetServerConfig::inline()
    });
    let old: Vec<Handle<Texture>> = (0..6)
        .map(|index| {
            let path = format!("old/{index}.tex");
            rig.files.insert(&path, "old");
            rig.assets.load::<Texture>(path)
        })
        .collect();
    rig.assets.wait_until_idle();
    drop(rig.assets.drain_events());

    // A scene change: the old scene is let go and the next one asked for.
    drop(old);
    let _next: Vec<Handle<Texture>> = (0..24)
        .map(|index| {
            let path = format!("next/{index}.tex");
            rig.files.insert(&path, "next");
            rig.assets.load::<Texture>(path)
        })
        .collect();
    let (mut loaded, mut unloaded, mut loaded_when_old_gone) = (0, 0, None);
    for _ in 0..40 {
        rig.assets.update();
        let events: Vec<String> = kinds(rig.assets.drain_events());
        assert!(events.len() <= 3, "{events:?}");
        loaded += events.iter().filter(|e| e.starts_with("loaded")).count();
        unloaded += events.iter().filter(|e| e.starts_with("unloaded")).count();
        if unloaded == 6 && loaded_when_old_gone.is_none() {
            loaded_when_old_gone = Some(loaded);
        }
    }
    assert_eq!((loaded, unloaded), (24, 6));
    // The old scene was gone well before the next one had fully arrived.
    assert!(
        loaded_when_old_gone.is_some_and(|loaded| loaded < 24),
        "{loaded_when_old_gone:?}"
    );
}

/// Run-length coding that counts how often it decodes.
#[derive(Default)]
struct CountingCodec {
    decodes: Arc<AtomicUsize>,
}

impl renew_asset::PackCodec for CountingCodec {
    fn id(&self) -> u32 {
        renew_asset::PackCodec::id(&RleCodec)
    }

    fn compress(&self, raw: &[u8]) -> Option<Vec<u8>> {
        renew_asset::PackCodec::compress(&RleCodec, raw)
    }

    fn decompress(&self, stored: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        self.decodes.fetch_add(1, Ordering::Relaxed);
        renew_asset::PackCodec::decompress(&RleCodec, stored, raw_len)
    }
}

#[test]
fn two_compressed_entries_read_in_turns_are_each_decoded_once() {
    let files = MemorySource::new();
    files.insert("a.bin", vec![1u8; 100_000]);
    files.insert("b.bin", vec![2u8; 100_000]);
    let options = PackOptions {
        codec: Some(&RleCodec),
        ..PackOptions::default()
    };
    let codec = CountingCodec::default();
    let decodes = Arc::clone(&codec.decodes);
    let pack = PackSource::from_bytes(pack_source(&files, &options).expect("pack"))
        .expect("source")
        .with_codec(Arc::new(codec));
    // Two streams read in turns, as two sounds playing at once would be.
    for offset in (0..100_000).step_by(10_000) {
        assert_eq!(pack.read_range("a.bin", offset, 4).expect("a"), [1u8; 4]);
        assert_eq!(pack.read_range("b.bin", offset, 4).expect("b"), [2u8; 4]);
    }
    assert_eq!(decodes.load(Ordering::Relaxed), 2);
}
