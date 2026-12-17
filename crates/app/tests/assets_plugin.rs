//! The asset server plugin, headless: loads complete inline, on the
//! same frame in every run.

#![allow(
    clippy::unwrap_used,
    clippy::items_after_statements,
    reason = "helpers that build packs and peek at assets"
)]

use std::path::PathBuf;

use renew_app::plugins::AssetsPlugin;
use renew_app::{App, AppError, Context, ErrorContext, Game, RunMode, Stage};
use renew_assets::{Asset, AssetLoader, AssetServer, BoxedError, Handle, LoadContext};

struct Text(String);
impl Asset for Text {}

struct TextLoader;
impl AssetLoader for TextLoader {
    type Asset = Text;
    fn extensions(&self) -> &[&str] {
        &["txt"]
    }
    fn load(&self, bytes: &[u8], _ctx: &mut LoadContext<'_>) -> Result<Text, BoxedError> {
        Ok(Text(core::str::from_utf8(bytes)?.to_string()))
    }
}

/// Asks for a text file when it starts and notes the frame it arrived.
struct Reader {
    greeting: Handle<Text>,
    arrived_on: Option<u64>,
}

impl Game for Reader {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        let server = ctx.resources.require::<AssetServer>()?;
        if self.arrived_on.is_none()
            && let Some(text) = server.get(&self.greeting)
        {
            assert_eq!(text.0, "hello");
            self.arrived_on = Some(ctx.time.frame());
        }
        Ok(())
    }
    fn digest(&self, _ctx: &Context) -> u64 {
        self.arrived_on.unwrap_or(u64::MAX)
    }
}

#[test]
fn an_asset_requested_at_start_arrives_on_the_same_frame_every_run() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("assets-plugin");
    renew_platform::fs::create_dir_all(&root).unwrap();
    renew_platform::fs::write(&root.join("greeting.txt"), b"hello").unwrap();

    let run = || {
        App::new("reader")
            .mode(RunMode::Headless)
            .ticks(Some(5))
            .plugin(AssetsPlugin::new().directory("test", root.clone()))
            // Another plugin's start-up system: the server is already there.
            .system(Stage::Startup, "register loaders", |ctx| {
                ctx.resources
                    .require::<AssetServer>()?
                    .register_loader(TextLoader);
                Ok(())
            })
            .run_with(|ctx| {
                let server = ctx.resources.require::<AssetServer>()?;
                Ok(Reader {
                    greeting: server.load::<Text>("greeting.txt"),
                    arrived_on: None,
                })
            })
            .context("running the reader")
            .unwrap()
    };
    let first = run();
    assert_ne!(first.digest, u64::MAX, "the text arrived");
    assert!(first.digest <= 2, "inline loading: by the second frame");
    assert_eq!(run().digest, first.digest);
}

/// Build a compressed pack holding `name` -> `text`, on disk at `path`.
fn write_pack(path: &std::path::Path, entries: &[(&str, &str)]) {
    let codec = renew_app::plugins::Lz4PackCodec;
    let mut builder = renew_asset::IndexedPackBuilder::new().codec(&codec);
    for (name, text) in entries {
        // Repetitive, so the codec has something to shrink.
        builder.insert(name, text.repeat(64).as_bytes()).unwrap();
    }
    renew_platform::fs::write(path, &builder.finish().unwrap()).unwrap();
}

fn read_text(app: App, name: &'static str) -> String {
    type Shared = std::rc::Rc<std::cell::RefCell<String>>;
    let seen = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let out = seen.clone();
    struct Peek(Shared, Handle<Text>);
    impl Game for Peek {
        fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
            let server = ctx.resources.require::<AssetServer>()?;
            if let Some(text) = server.get(&self.1) {
                self.0.borrow_mut().clone_from(&text.0);
            }
            Ok(())
        }
    }
    app.system(Stage::Startup, "register loaders", |ctx| {
        ctx.resources
            .require::<AssetServer>()?
            .register_loader(TextLoader);
        Ok(())
    })
    .run_with(move |ctx| {
        let server = ctx.resources.require::<AssetServer>()?;
        Ok(Peek(out, server.load::<Text>(name)))
    })
    .unwrap();
    seen.take()
}

#[test]
fn a_compressed_pack_is_mounted_and_a_loose_file_overrides_what_it_holds() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("assets-plugin-pack");
    renew_platform::fs::create_dir_all(&root).unwrap();
    let pack = root.join("data.pack");
    write_pack(
        &pack,
        &[
            ("only_packed.txt", "packed "),
            ("both.txt", "from the pack "),
        ],
    );
    let loose = root.join("loose");
    renew_platform::fs::create_dir_all(&loose).unwrap();
    renew_platform::fs::write(&loose.join("both.txt"), b"from the folder").unwrap();

    let app = || {
        App::new("packs")
            .mode(RunMode::Headless)
            .ticks(Some(4))
            .plugin(
                AssetsPlugin::new()
                    .config(renew_assets::AssetServerConfig::inline())
                    .pack("data", &pack)
                    .directory("loose", &loose),
            )
    };
    assert_eq!(read_text(app(), "only_packed.txt"), "packed ".repeat(64));
    assert_eq!(read_text(app(), "both.txt"), "from the folder");
}

#[test]
fn a_later_pack_wins_over_an_earlier_one() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("assets-plugin-two-packs");
    renew_platform::fs::create_dir_all(&root).unwrap();
    let (first, second) = (root.join("a.pack"), root.join("b.pack"));
    write_pack(&first, &[("x.txt", "first ")]);
    write_pack(&second, &[("x.txt", "second ")]);
    let app = App::new("two-packs")
        .mode(RunMode::Headless)
        .ticks(Some(4))
        .plugin(AssetsPlugin::new().pack("a", &first).pack("b", &second));
    assert_eq!(read_text(app, "x.txt"), "second ".repeat(64));
}

#[test]
fn a_pack_that_cannot_be_opened_stops_the_run_naming_it() {
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-such.pack");
    let error = App::new("bad-pack")
        .mode(RunMode::Headless)
        .ticks(Some(1))
        .plugin(AssetsPlugin::new().pack("p", &missing))
        .run(())
        .unwrap_err();
    assert!(error.to_string().contains("no-such.pack"), "{error}");
}
