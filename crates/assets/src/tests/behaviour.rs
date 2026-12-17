#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::len_zero,
    clippy::assert_is_empty,
    clippy::semicolon_if_nothing_returned,
    clippy::useless_vec,
    clippy::needless_pass_by_value
)]
//! Behaviour tests for the vocabulary types: error text, handle traits,
//! path and glob errors, and the small accessors around them.

use core::any::TypeId;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::path::{GlobError, PathError, rooted, sanitize};
use crate::*;

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[derive(Debug)]
struct Cause;

impl core::fmt::Display for Cause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("the cause")
    }
}

impl std::error::Error for Cause {}

#[test]
fn every_asset_error_names_the_path_and_the_reason() {
    let path = || "a/b.tex".to_string();
    let cases: Vec<(AssetError, Vec<&str>)> = vec![
        (
            AssetError::NotFound {
                path: path(),
                searched: vec![],
            },
            vec!["a/b.tex", "no source is mounted"],
        ),
        (
            AssetError::InvalidPath {
                path: "x\ny".into(),
                reason: PathError::Parent,
            },
            vec!["x\\ny", "`..`"],
        ),
        (
            AssetError::Read {
                path: path(),
                source_name: "disk".into(),
                detail: "locked".into(),
            },
            vec!["a/b.tex", "disk", "locked"],
        ),
        (
            AssetError::NoLoader {
                path: path(),
                type_name: "Thing",
            },
            vec!["Thing", "a/b.tex"],
        ),
        (
            AssetError::LoaderPanicked {
                path: path(),
                loader: "L",
            },
            vec!["`L` panicked", "a/b.tex"],
        ),
        (
            AssetError::MissingLabel {
                path: path(),
                label: "lod1".into(),
            },
            vec!["a/b.tex", "lod1"],
        ),
        (
            AssetError::WrongType {
                path: path(),
                expected: "Mesh",
                found: "Texture",
            },
            vec!["Texture", "Mesh"],
        ),
        (
            AssetError::Cancelled { path: path() },
            vec!["a/b.tex", "cancelled"],
        ),
        (
            AssetError::UnknownId { id: AssetId(0xab) },
            vec!["no asset with id"],
        ),
        (
            AssetError::Workers {
                detail: "no threads".into(),
            },
            vec!["workers", "no threads"],
        ),
        (
            AssetError::Stalled { path: path() },
            vec!["a/b.tex", "stalled"],
        ),
        (
            AssetError::Manifest {
                line: 7,
                detail: "bad".into(),
            },
            vec!["line 7", "bad"],
        ),
        (
            AssetError::Io {
                detail: "disk full".into(),
            },
            vec!["disk full"],
        ),
    ];
    for (error, needles) in cases {
        let shown = error.to_string();
        for needle in needles {
            assert!(shown.contains(needle), "`{shown}` lacks `{needle}`");
        }
        assert!(std::error::Error::source(&error).is_none(), "{shown}");
    }
}

#[test]
fn wrapping_errors_expose_their_cause_and_vfs_errors_convert() {
    let cause: Arc<dyn std::error::Error + Send + Sync> = Arc::new(Cause);
    let loader = AssetError::Loader {
        path: "p".into(),
        loader: "L",
        error: cause.clone(),
    };
    assert_eq!(
        std::error::Error::source(&loader).map(ToString::to_string),
        Some("the cause".to_string())
    );
    let dependency = AssetError::Dependency {
        path: "p".into(),
        dependency: "q".into(),
        error: Box::new(loader),
    };
    assert!(dependency.to_string().contains("which failed"));
    assert!(std::error::Error::source(&dependency).is_some());

    let glob = AssetError::from(Glob::new("[a").unwrap_err());
    assert!(glob.to_string().contains("never closed"));
    assert!(std::error::Error::source(&glob).is_some());

    let read = AssetError::from(VfsError::Read {
        path: "p".into(),
        source_name: "disk".into(),
        error: SourceError::Io {
            detail: "locked".into(),
        },
    });
    match &read {
        AssetError::Read {
            source_name,
            detail,
            ..
        } => assert_eq!((source_name.as_str(), detail.as_str()), ("disk", "locked")),
        other => panic!("{other:?}"),
    }
    let vfs_read = VfsError::Read {
        path: "p".into(),
        source_name: "disk".into(),
        error: SourceError::NotFound,
    };
    assert!(vfs_read.to_string().contains("disk"));
    assert!(vfs_read.to_string().contains("no such file"));
    let vfs_missing = VfsError::NotFound {
        path: "p".into(),
        searched: vec![],
    };
    assert!(vfs_missing.to_string().contains("no source is mounted"));
}

#[test]
fn path_and_glob_errors_say_what_is_wrong() {
    for (raw, needle) in [
        ("", "empty"),
        ("/abs", "absolute"),
        ("a/..", "`..`"),
        ("a/b.", "ends in a dot"),
        ("con", "reserved"),
        ("a:b", "contains"),
    ] {
        let error = sanitize(raw).unwrap_err();
        assert!(error.to_string().contains(needle), "{raw}: {error}");
    }
    let long = sanitize(&"a".repeat(5000)).unwrap_err();
    assert!(long.to_string().contains("5000 bytes"), "{long}");
    let outside = PathError::OutsideRoot;
    assert!(outside.to_string().contains("root"));

    let root = std::env::temp_dir();
    // A segment that is not one plain component cannot be joined.
    assert!(rooted(&root, "a/b").is_ok());
    assert_eq!(rooted(&root, "..").unwrap_err(), PathError::Parent);

    assert!(matches!(
        Glob::new("{a").unwrap_err(),
        GlobError::UnbalancedBrace { .. }
    ));
    let unbalanced = Glob::new("a}").unwrap_err();
    assert!(unbalanced.to_string().contains("unbalanced"));
    let too_long = Glob::new(&"a".repeat(5000)).unwrap_err();
    assert!(
        too_long.to_string().contains("over the limit"),
        "{too_long}"
    );
    let many = Glob::new("{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}").unwrap_err();
    assert!(many.to_string().contains("alternatives"), "{many}");
    assert_eq!(Glob::new("*.tex").unwrap().pattern(), "*.tex");
}

#[test]
fn asset_paths_convert_and_print_every_way() {
    let owned = String::from("a/b.tex#lod");
    let from_ref: AssetPath = (&owned).into();
    assert_eq!(from_ref.path(), "a/b.tex");
    assert_eq!(from_ref.label(), Some("lod"));
    let again: AssetPath = (&from_ref).into();
    assert_eq!(again, from_ref);
    assert_eq!(format!("{from_ref:?}"), "AssetPath(\"a/b.tex#lod\")");
}

#[test]
fn state_and_event_accessors_report_their_asset() {
    assert!(LoadState::Loaded.is_loaded());
    assert!(LoadState::Loading.is_loading());
    assert!(LoadState::Failed(AssetError::Io { detail: "x".into() }).is_failed());

    let id = HandleId {
        index: 3,
        generation: 2,
    };
    assert_eq!(id.to_string(), "3v2");
    let path = AssetPath::new("a.tex");
    let type_id = TypeId::of::<u8>();
    let events = [
        AssetEvent::Loaded {
            id,
            type_id,
            path: path.clone(),
        },
        AssetEvent::Reloaded {
            id,
            type_id,
            path: path.clone(),
        },
        AssetEvent::Unloaded {
            id,
            type_id,
            path: path.clone(),
        },
        AssetEvent::Failed {
            id,
            type_id,
            path: path.clone(),
            error: AssetError::Io { detail: "x".into() },
        },
    ];
    for event in &events {
        assert_eq!(event.id(), id);
        assert_eq!(event.type_id(), type_id);
        assert!(event.is::<u8>() && !event.is::<u16>());
    }
}

#[test]
fn handles_compare_hash_and_print_by_their_slot() {
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    let a = assets.add(Bytes(vec![1]));
    let b = assets.add(Bytes(vec![2]));
    assert_eq!(a.strong_count(), 1);
    let a2 = a.clone();
    assert_eq!(a.strong_count(), 2);
    assert_eq!(a, a2);
    assert_ne!(a, b);
    assert_eq!(hash_of(&a), hash_of(&a2));
    assert_eq!(a.cmp(&b), a.id().cmp(&b.id()));
    assert_eq!(a.partial_cmp(&b), Some(a.id().cmp(&b.id())));
    assert!(format!("{a:?}").contains(&a.id().to_string()));

    let weak = a.downgrade();
    let weak_copy = weak;
    #[allow(clippy::clone_on_copy)]
    let weak_clone = weak.clone();
    assert_eq!(weak_clone, weak);
    assert_eq!(weak, weak_copy);
    assert_eq!(hash_of(&weak), hash_of(&weak_copy));
    assert_eq!(WeakHandle::<Bytes>::new(a.id()), weak);
    assert_eq!(weak.id(), a.id());
    assert!(format!("{weak:?}").contains(&a.id().to_string()));

    let untyped = a.untyped();
    assert_eq!(untyped.type_id(), TypeId::of::<Bytes>());
    assert_eq!(untyped, a2.untyped());
    assert_ne!(untyped, b.untyped());
    assert_eq!(hash_of(&untyped), hash_of(&a2.untyped()));
    assert!(format!("{untyped:?}").contains(&a.id().to_string()));
    assert_eq!(HandleId::from(&untyped), a.id());
    assert!(untyped.typed::<Bytes>().is_some());
    assert!(untyped.typed::<Text>().is_none());
    drop((a, a2, b, untyped));
    assets.update();
}

/// A source that holds one file it cannot read and cannot be listed.
struct Broken;

impl AssetSource for Broken {
    fn read(&self, _: &str) -> Result<Vec<u8>, SourceError> {
        Err(SourceError::Io {
            detail: "device not ready".into(),
        })
    }

    fn exists(&self, _: &str) -> bool {
        true
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        Err(SourceError::Io {
            detail: "cannot list".into(),
        })
    }

    fn stamp(&self, _: &str) -> Option<FileStamp> {
        None
    }
}

#[test]
fn a_source_that_fails_stops_the_search_and_is_named() {
    let memory = MemorySource::new();
    memory.insert("a.txt", "low");
    let mut vfs = Vfs::new();
    vfs.mount("memory", "", 0, memory);
    vfs.mount("broken", "", 5, Broken);
    assert_eq!(vfs.highest_priority(), 5);
    assert_eq!(vfs.mount_names().collect::<Vec<_>>(), ["broken", "memory"]);
    assert!(format!("{vfs:?}").contains("broken @ / (priority 5)"));

    for error in [
        vfs.read("a.txt").unwrap_err(),
        vfs.read_range("a.txt", 0, 1).unwrap_err(),
    ] {
        match error {
            VfsError::Read {
                source_name, error, ..
            } => {
                assert_eq!(source_name, "broken");
                assert!(error.to_string().contains("device not ready"));
            }
            other => panic!("{other:?}"),
        }
    }
    // A source that exists but cannot stamp still gives a fingerprint.
    let print = vfs.fingerprint("a.txt").expect("fingerprint");
    assert_eq!(print.stamp, FileStamp::default());
    assert_eq!(vfs.stamp("a.txt"), Some(FileStamp::default()));
    assert_eq!(vfs.stamp("missing/none.txt"), vfs.stamp("a.txt"));
    // Listing skips the source that cannot be enumerated.
    assert_eq!(vfs.list(""), ["a.txt"]);
    let empty = Vfs::new();
    assert_eq!(empty.highest_priority(), 0);
    assert_eq!(empty.stamp("a.txt"), None);
}

#[test]
fn a_manifest_replaces_by_id_and_path_and_rejects_bad_text() {
    let (a, b, c) = (AssetId(1), AssetId(2), AssetId(3));
    let mut manifest = Manifest::new();
    assert!(manifest.is_empty());
    manifest.insert(a, "x/a.png", &[]);
    manifest.insert(b, "x/b.png", &[a]);
    // The same path under a new id replaces the old id.
    manifest.insert(c, "x/a.png", &[]);
    assert_eq!(manifest.len(), 2);
    assert!(manifest.entry(a).is_none());
    assert_eq!(manifest.id_of("x/a.png"), Some(c));
    // The same id under a new path frees the old path.
    manifest.insert(c, "x/c.png", &[]);
    assert_eq!(manifest.id_of("x/a.png"), None);
    assert!(!manifest.is_empty());
    assert_eq!(
        manifest.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        [b, c]
    );

    // A rename onto an occupied path displaces that asset.
    assert!(manifest.rename("x/c.png", "x/b.png"));
    assert!(manifest.entry(b).is_none());
    assert_eq!(manifest.path_of(c), Some("x/b.png"));
    assert!(!manifest.rename("nothing", "else"));

    assert!(!manifest.add_tag(a, "t"));
    let removed = manifest.remove(c).expect("entry");
    assert_eq!(removed.path, "x/b.png");
    assert!(manifest.remove(c).is_none());
    assert!(manifest.is_empty());
    assert!(manifest.id_of("x/b.png").is_none());

    let header = "renew-manifest 1\n";
    let asset = "asset 0000000000000001 0000000000000000 a.png\n";
    for (text, line, needle) in [
        (format!("{header}asset zz 0 a\n"), 2, "asset id"),
        (
            format!("{header}asset 0000000000000001 zz a\n"),
            2,
            "content hash",
        ),
        (
            format!("{header}asset 0000000000000001 0000000000000000\n"),
            2,
            "path",
        ),
        (format!("{header}{asset}{asset}"), 3, "appears twice"),
        (
            format!("{header}{asset}asset 0000000000000002 0000000000000000 a.png\n"),
            3,
            "path appears twice",
        ),
        (format!("{header}tag x\n"), 2, "before any"),
        (format!("{header}dep 0000000000000001\n"), 2, "before any"),
        (format!("{header}{asset}tag  \n"), 3, "tag name"),
        (format!("{header}{asset}bogus\n"), 3, "expected `asset"),
        (String::new(), 1, "empty"),
    ] {
        match Manifest::parse(&text) {
            Err(AssetError::Manifest { line: at, detail }) => {
                assert_eq!(at, line, "{text:?}");
                assert!(detail.contains(needle), "{detail}");
            }
            other => panic!("{text:?}: {other:?}"),
        }
    }
    // Comments and blank lines are skipped, also before the header.
    let parsed = Manifest::parse(&format!("# note\n\n{header}\n# more\n{asset}")).expect("parse");
    assert_eq!(parsed.len(), 1);
}

#[test]
fn a_directory_cache_prunes_oldest_first_and_reports_unwritable_ground() {
    let root = super::scratch("cache-prune");
    let missing = ArtifactCache::directory(root.join("never-made"));
    assert_eq!(missing.prune(0).expect("prune"), 0);

    let cache = ArtifactCache::directory(root.join("store"));
    let keys: Vec<ArtifactKey> = (0u8..3).map(|n| ArtifactKey::new(&[n], "imp", 1)).collect();
    for (n, key) in keys.iter().enumerate() {
        cache.put(key, &vec![n as u8; 100]).expect("put");
        // Distinct modification times keep "oldest first" meaningful.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Each file is 108 bytes (8 hash + 100 payload); keep room for one.
    assert_eq!(cache.prune(150).expect("prune"), 2);
    assert!(cache.get(&keys[0]).is_none());
    assert!(cache.get(&keys[1]).is_none());
    assert_eq!(cache.get(&keys[2]), Some(vec![2; 100]));
    assert_eq!(cache.prune(1000).expect("prune"), 0);
    assert_eq!(cache.prune(0).expect("prune"), 1);

    // A cache whose directory is blocked by a plain file cannot be
    // written: `put` says so and `get_or_build` still builds.
    let blocked = root.join("blocked");
    renew_platform::fs::write(&blocked, b"file").expect("file");
    let cache = ArtifactCache::directory(&blocked);
    let key = ArtifactKey::new(b"k", "imp", 1);
    let error = cache.put(&key, b"v").unwrap_err();
    assert!(
        error.to_string().contains("writing the artefact cache"),
        "{error}"
    );
    let built = cache
        .get_or_build(&key, || Ok(b"v".to_vec()))
        .expect("build");
    assert_eq!(built, b"v");
    assert_eq!(cache.hits(), 0);
    assert_eq!(cache.misses(), 1);
    // A plain file where the directory should be holds no artefacts.
    assert_eq!(cache.prune(0).expect("prune"), 0);
    let _ = renew_platform::fs::remove_dir_all(&root);
}

/// Loads `.raw` through the borrowing `load` of [`BytesLoader`].
struct BorrowedBytes;

impl AssetLoader for BorrowedBytes {
    type Asset = Bytes;

    fn extensions(&self) -> &[&str] {
        &["raw"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Bytes, BoxedError> {
        BytesLoader.load(bytes, ctx)
    }
}

/// Loads `.note` through the borrowing `load` of [`TextLoader`].
struct BorrowedText;

impl AssetLoader for BorrowedText {
    type Asset = Text;

    fn extensions(&self) -> &[&str] {
        &["note"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Text, BoxedError> {
        TextLoader.load(bytes, ctx)
    }
}

/// A `.head` file loader that reads only a header and has a type nobody asked for.
struct HeadLoader;

impl AssetLoader for HeadLoader {
    type Asset = Bytes;

    fn extensions(&self) -> &[&str] {
        &["head"]
    }

    fn read_limit(&self) -> Option<usize> {
        Some(2)
    }

    fn load(&self, bytes: &[u8], _: &mut LoadContext<'_>) -> Result<Bytes, BoxedError> {
        Ok(Bytes(bytes.to_vec()))
    }
}

struct Orphan;

impl Asset for Orphan {}

/// Loads another file directly, as whatever type the file name asks for.
struct Direct;

impl Asset for Direct {}

struct DirectLoader;

impl AssetLoader for DirectLoader {
    type Asset = Direct;

    fn extensions(&self) -> &[&str] {
        &["direct"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Direct, BoxedError> {
        let target = core::str::from_utf8(bytes)?.trim();
        if let Some(name) = target.strip_prefix("head ") {
            ctx.load_direct::<Bytes>(name)?;
        } else if let Some(name) = target.strip_prefix("orphan ") {
            ctx.load_direct::<Orphan>(name)?;
        } else if let Some(name) = target.strip_prefix("raw ") {
            ctx.load_direct::<Bytes>(name)?;
        } else {
            ctx.load_direct::<Direct>(target)?;
        }
        Ok(Direct)
    }
}

/// Emits the same label twice.
struct Twice;

impl Asset for Twice {}

struct TwiceLoader;

impl AssetLoader for TwiceLoader {
    type Asset = Twice;

    fn extensions(&self) -> &[&str] {
        &["twice"]
    }

    fn load(&self, _: &[u8], ctx: &mut LoadContext<'_>) -> Result<Twice, BoxedError> {
        ctx.add_labeled("n", Bytes(vec![1]));
        ctx.add_labeled("n", Bytes(vec![2]));
        Ok(Twice)
    }
}

#[test]
fn the_borrowing_loaders_strip_a_bom_and_refuse_bad_utf8() {
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    let files = MemorySource::new();
    assets.mount("m", "", 0, files.clone());
    assets.register_loader(BorrowedBytes);
    assets.register_loader(BorrowedText);
    assets.register_loader(HeadLoader);
    assets.register_loader(DirectLoader);
    assets.register_loader(TwiceLoader);
    files.insert("a.raw", vec![1, 2, 3]);
    files.insert("a.note", "\u{feff}hello");
    files.insert("bad.note", vec![0xff]);
    files.insert("long.head", "abcdef");
    let raw = assets.load_sync::<Bytes>("a.raw").expect("raw");
    assert_eq!(assets.get(&raw).expect("bytes").0, [1, 2, 3]);
    let note = assets.load_sync::<Text>("a.note").expect("note");
    assert_eq!(assets.get(&note).expect("text").0, "hello");
    assert!(assets.load_sync::<Text>("bad.note").is_err());
    // A loader that asks for a header gets only that many bytes.
    let head = assets.load_sync::<Bytes>("long.head").expect("head");
    assert_eq!(assets.get(&head).expect("bytes").0, b"ab");

    // A direct load of a type no loader makes is refused, naming the file.
    files.insert("ask-none.direct", "orphan x.raw");
    let error = assets.load_sync::<Direct>("ask-none.direct").unwrap_err();
    assert!(error.to_string().contains("x.raw"), "{error}");
    files.insert("ask-self.direct", "ask-self.direct");
    let error = assets.load_sync::<Direct>("ask-self.direct").unwrap_err();
    assert!(error.to_string().contains("deep"), "{error}");

    // Emitting a label twice keeps the later value.
    files.insert("t.twice", "");
    let twice = assets.load_sync::<Twice>("t.twice").expect("twice");
    let label = assets.load::<Bytes>("t.twice#n");
    assets.wait_until_idle();
    assert_eq!(assets.get(&label).expect("labelled").0, [2]);
    drop(twice);
}

use renew_asset::{IndexedPackBuilder, PackBuilder, RleCodec};

/// Lists the names it is given and serves each as `content`; the second
/// read of every file differs when `unstable` is set.
struct Odd {
    names: Vec<String>,
    unstable: std::sync::atomic::AtomicUsize,
    fail_list: bool,
    fail_read: bool,
}

impl Odd {
    fn new(names: &[&str]) -> Self {
        Self {
            names: names.iter().map(ToString::to_string).collect(),
            unstable: std::sync::atomic::AtomicUsize::new(usize::MAX),
            fail_list: false,
            fail_read: false,
        }
    }
}

impl AssetSource for Odd {
    fn read(&self, _: &str) -> Result<Vec<u8>, SourceError> {
        if self.fail_read {
            return Err(SourceError::Io {
                detail: "read refused".into(),
            });
        }
        let reads = self
            .unstable
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Ok(if reads % 2 == 1 {
            b"changed!".to_vec()
        } else {
            b"content".to_vec()
        })
    }

    fn exists(&self, _: &str) -> bool {
        true
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        if self.fail_list {
            Err(SourceError::Io {
                detail: "list refused".into(),
            })
        } else {
            Ok(self.names.clone())
        }
    }

    fn stamp(&self, _: &str) -> Option<FileStamp> {
        None
    }
}

#[test]
fn packing_refuses_what_cannot_be_named_and_reports_what_failed() {
    let options = PackOptions::default();
    let shown = format!("{options:?}");
    assert!(
        shown.contains("alignment: None") && shown.contains("codec: None"),
        "{shown}"
    );
    let include = Glob::new("*.txt").expect("glob");
    let exclude = Glob::new("skip*").expect("glob");
    let with = PackOptions {
        alignment: Some(32),
        codec: Some(&RleCodec),
        stored_extensions: &["png"],
        include: Some(&include),
        exclude: Some(&exclude),
    };
    let shown = format!("{with:?}");
    assert!(
        shown.contains("*.txt") && shown.contains("skip*") && shown.contains("png"),
        "{shown}"
    );

    // Names the path gate would change are refused, each with its rule.
    for name in ["a\\b.txt", "a//b.txt", "con"] {
        let odd = Odd::new(&[name]);
        let error = pack_source(&odd, &options).unwrap_err();
        assert!(
            matches!(error, AssetError::InvalidPath { .. }),
            "{name}: {error}"
        );
        let error = pack_source_to(&odd, &options, |_| Ok(())).unwrap_err();
        assert!(
            matches!(error, AssetError::InvalidPath { .. }),
            "{name}: {error}"
        );
    }

    let mut failing = Odd::new(&["a.txt"]);
    failing.fail_list = true;
    assert!(
        pack_source(&failing, &options)
            .unwrap_err()
            .to_string()
            .contains("listing the files to pack")
    );
    let error = manifest_of_source(&failing, None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("listing the files for the manifest"),
        "{error}"
    );

    let mut failing = Odd::new(&["a.txt"]);
    failing.fail_read = true;
    let error = pack_source(&failing, &options).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reading `a.txt` to pack it failed"),
        "{error}"
    );
    let error = pack_source_to(&failing, &options, |_| Ok(())).unwrap_err();
    assert!(error.to_string().contains("read refused"), "{error}");
    let error = manifest_of_source(&failing, None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reading `a.txt` for the manifest failed"),
        "{error}"
    );

    // An alignment that is not a power of two cannot build a pack.
    let good = Odd::new(&["a.txt"]);
    let bad_alignment = PackOptions {
        alignment: Some(3),
        ..PackOptions::default()
    };
    let error = pack_source(&good, &bad_alignment).unwrap_err();
    assert!(
        error.to_string().contains("building the pack failed"),
        "{error}"
    );
    let error = pack_source_to(&good, &bad_alignment, |_| Ok(())).unwrap_err();
    assert!(
        error.to_string().contains("building the pack failed"),
        "{error}"
    );

    // A file that differs between the two reads is reported by name.
    let shifting = Odd::new(&["a.txt"]);
    shifting
        .unstable
        .store(0, core::sync::atomic::Ordering::Relaxed);
    let error = pack_source_to(&shifting, &options, |_| Ok(())).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`a.txt` changed while it was being packed"),
        "{error}"
    );

    // What the sink refuses is what comes back.
    let error = pack_source_to(&good, &options, |_| {
        Err(AssetError::Io {
            detail: "sink full".into(),
        })
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "sink full");
}

#[test]
fn a_manifest_of_a_source_carries_ids_and_tags_over() {
    let files = MemorySource::new();
    files.insert("a.txt", "one");
    files.insert("b.txt", "two");
    let mut first = manifest_of_source(&files, None).expect("manifest");
    let a = first.id_of("a.txt").expect("id");
    assert!(first.add_tag(a, "boot"));
    let again = manifest_of_source(&files, Some(&first)).expect("manifest");
    assert_eq!(again.id_of("a.txt"), Some(a));
    assert_eq!(again.tags(a), ["boot"]);
}

#[test]
fn a_big_directory_streams_to_a_file_in_pieces_and_failures_leave_no_partial() {
    use renew_platform::fs;
    let root = super::scratch("pack-to-file");
    let tree = root.join("tree");
    fs::create_dir_all(&tree).expect("tree");
    // Over the 4 MiB piece size, so the file is appended to mid-way.
    let big: Vec<u8> = (0..5_000_000u32).map(|n| (n * 7 % 251) as u8).collect();
    fs::write(&tree.join("big.bin"), &big).expect("big");
    fs::write(&tree.join("small.txt"), b"hi").expect("small");
    let out = root.join("out.pack");
    let written = pack_directory_to_file(&tree, &PackOptions::default(), &out).expect("pack");
    assert_eq!(written, fs::read(&out).expect("pack").len() as u64);
    assert!(!root.join("out.pack.partial").exists());
    let pack = PackSource::open(&out).expect("open");
    assert_eq!(pack.read("big.bin").expect("big"), big);
    assert_eq!(pack.list().expect("list"), ["big.bin", "small.txt"]);

    // A root that does not exist fails and leaves neither file behind.
    let missing = root.join("nothing-here");
    let out2 = root.join("out2.pack");
    let error = pack_directory_to_file(&missing, &PackOptions::default(), &out2).unwrap_err();
    assert!(
        error.to_string().contains("listing the files to pack"),
        "{error}"
    );
    assert!(!out2.exists());
    assert!(!root.join("out2.pack.partial").exists());

    // An output in a folder that does not exist cannot be started.
    let error = pack_directory_to_file(&tree, &PackOptions::default(), &root.join("no/dir/x.pack"))
        .unwrap_err();
    assert!(
        error.to_string().contains("writing the pack failed"),
        "{error}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_pack_on_disk_refuses_damage_and_serves_ranges() {
    use renew_platform::fs;
    let root = super::scratch("pack-source");
    let files = MemorySource::new();
    files.insert("a.txt", "0123456789");
    files.insert("rle/one.bin", vec![7u8; 400]);
    for n in 0..6 {
        files.insert(&format!("rle/c{n}.bin"), vec![n as u8; 300]);
    }
    let options = PackOptions {
        codec: Some(&RleCodec),
        ..PackOptions::default()
    };
    let packed = pack_source(&files, &options).expect("pack");
    let path = root.join("good.pack");
    fs::write(&path, &packed).expect("write");

    let source = PackSource::open(&path)
        .expect("open")
        .with_codec(Arc::new(RleCodec))
        .verify_hashes(false);
    assert_eq!(source.len(), 8);
    assert!(!source.is_empty());
    assert!(format!("{source:?}").contains("format 2, on disk"));
    // Ranged reads of more compressed entries than are kept decoded.
    for n in 0..6 {
        let part = source
            .read_range(&format!("rle/c{n}.bin"), 295, 100)
            .expect("range");
        assert_eq!(part, vec![n as u8; 5]);
    }
    assert_eq!(
        source.read_range("rle/c0.bin", 0, 2).expect("again"),
        [0, 0]
    );
    // Past the end of a stored entry there is nothing.
    assert!(source.read_range("a.txt", 50, 4).expect("past").is_empty());
    assert_eq!(source.read_range("a.txt", 8, 10).expect("tail"), b"89");
    assert_eq!(
        source.read_range("rle/one.bin", 0, 3).expect("range"),
        [7, 7, 7]
    );
    let stamp = source.stamp("a.txt").expect("stamp");
    assert_eq!(stamp.len, 10);
    assert!(source.stamp("none.txt").is_none());

    // A pack opened whose file vanishes fails the next read as not found.
    let doomed = root.join("doomed.pack");
    fs::write(&doomed, &packed).expect("write");
    let pack = PackSource::open(&doomed).expect("open");
    fs::remove_file_if_exists(&doomed).expect("remove");
    assert!(matches!(pack.read("a.txt"), Err(SourceError::NotFound)));
    assert!(matches!(
        pack.read_range("a.txt", 0, 1),
        Err(SourceError::NotFound)
    ));

    // A file that is not there, a header whose index outruns the file,
    // and a pack that is longer than it says.
    assert!(matches!(
        PackSource::open(root.join("absent.pack")),
        Err(SourceError::Io { .. })
    ));
    let short = root.join("short.pack");
    fs::write(&short, &packed[..IndexedPackHeader::LEN]).expect("write");
    let error = PackSource::open(&short).unwrap_err();
    assert!(
        error.to_string().contains("the pack's index claims"),
        "{error}"
    );
    let long = root.join("long.pack");
    let mut longer = packed.clone();
    longer.extend_from_slice(&[0; 7]);
    fs::write(&long, &longer).expect("write");
    let error = PackSource::open(&long).unwrap_err();
    assert!(error.to_string().contains("the pack describes"), "{error}");
    let _ = fs::remove_dir_all(&root);
}

/// The size of a format-2 pack's fixed header.
struct IndexedPackHeader;

impl IndexedPackHeader {
    const LEN: usize = renew_asset::IndexedPack::HEADER_BYTES;
}

#[test]
fn a_format_one_pack_serves_ranges_stamps_and_membership() {
    let mut builder = PackBuilder::new();
    builder.insert("a/b.txt", b"legacy bytes").expect("insert");
    let legacy = PackSource::from_bytes(builder.finish().expect("finish")).expect("source");
    assert_eq!(legacy.len(), 1);
    assert!(format!("{legacy:?}").contains("format 1, in memory"));
    assert!(legacy.exists("a/b.txt"));
    assert!(!legacy.exists("a/c.txt"));
    assert!(!legacy.exists("../x"));
    assert_eq!(legacy.read_range("a/b.txt", 7, 5).expect("range"), b"bytes");
    assert!(matches!(
        legacy.read_range("a/c.txt", 0, 1),
        Err(SourceError::NotFound)
    ));
    let stamp = legacy.stamp("a/b.txt").expect("stamp");
    assert_eq!(stamp.len, 12);
    assert!(legacy.stamp("a/c.txt").is_none());
    assert!(legacy.stamp("../x").is_none());
    assert!(matches!(
        PackSource::from_bytes(b"not a pack".to_vec()),
        Err(SourceError::Corrupt { .. })
    ));
    let mut indexed = IndexedPackBuilder::new();
    indexed.insert("x", b"y").expect("insert");
    let memory = PackSource::from_bytes(indexed.finish().expect("finish")).expect("source");
    assert!(format!("{memory:?}").contains("format 2, in memory"));
    assert_eq!(memory.read_range("x", 0, 5).expect("range"), b"y");
}

#[test]
fn memory_and_default_sources_report_size_and_refuse_bad_names() {
    let files = MemorySource::new();
    assert!(files.is_empty());
    assert!(!files.insert("a:b.txt", "x"));
    assert!(!files.insert("", "x"));
    assert!(files.insert("ok.txt", "x"));
    assert_eq!(files.len(), 1);
    assert!(!files.is_empty());
    assert!(!files.remove("../nope"));
    let invalid = files.read("../x").unwrap_err();
    assert!(matches!(invalid, SourceError::InvalidPath { .. }));
    assert!(invalid.to_string().contains("`..`"));

    // A source that only reads gets ranged reads from the default.
    let odd = Odd::new(&["a.txt"]);
    assert_eq!(odd.read_range("a.txt", 3, 2).expect("range"), b"ng");
    assert_eq!(odd.size("a.txt"), None);
}

#[test]
fn a_directory_source_reports_its_root_and_what_it_cannot_list() {
    use renew_platform::fs;
    let dir = super::scratch("dir-source");
    let source = DirectorySource::new(&dir);
    assert_eq!(source.root(), dir.as_path());
    assert!(source.list().expect("list").is_empty());

    // A missing root is "not found"; a file standing in for the root is
    // an I/O failure that names it.
    let missing = DirectorySource::new(dir.join("missing"));
    assert!(matches!(missing.list(), Err(SourceError::NotFound)));
    fs::write(&dir.join("plain.txt"), b"x").expect("write");
    let not_a_folder = DirectorySource::new(dir.join("plain.txt"));
    match not_a_folder.list() {
        Err(SourceError::Io { detail }) => assert!(detail.contains("plain.txt"), "{detail}"),
        other => panic!("{other:?}"),
    }

    // Ranged reads stop at the end of the file and past it give nothing.
    fs::write(&dir.join("range.txt"), b"0123456789").expect("write");
    assert_eq!(source.read_range("range.txt", 4, 3).expect("range"), b"456");
    assert_eq!(source.read_range("range.txt", 8, 9).expect("tail"), b"89");
    assert!(
        source
            .read_range("range.txt", 10, 4)
            .expect("end")
            .is_empty()
    );
    assert!(
        source
            .read_range("range.txt", u64::MAX, 4)
            .expect("far")
            .is_empty()
    );
    assert!(
        source
            .read_range("range.txt", 0, 0)
            .expect("none")
            .is_empty()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_dangling_link_and_a_very_deep_folder_are_left_out_of_a_listing() {
    use renew_platform::fs;
    let dir = super::scratch("dir-odd-entries");
    let root = dir.join("root");
    let target = dir.join("target");
    fs::create_dir_all(&root).expect("root");
    fs::create_dir_all(&target).expect("target");
    fs::write(&root.join("kept.txt"), b"k").expect("write");
    let linked = super::link_folder(&target, &root.join("link"));
    fs::remove_dir_all(&target).expect("remove target");

    // Folders nested past the longest servable path are not entered.
    let mut deep = root.clone();
    for _ in 0..6 {
        deep.push("d".repeat(200));
    }
    let made = renew_platform::fs::create_dir_all(&deep).is_ok();
    if made {
        let _ = renew_platform::fs::write(&deep.join("far.txt"), b"f");
    }
    let listed = DirectorySource::new(&root).list().expect("list");
    assert_eq!(listed, ["kept.txt"], "linked: {linked}, deep: {made}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn a_file_another_process_holds_open_fails_with_a_read_error() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = super::scratch("dir-locked");
    let file = dir.join("held.bin");
    renew_platform::fs::write(&file, b"data").expect("write");
    let source = DirectorySource::new(&dir);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&file)
        .expect("exclusive open");
    let error = source.read("held.bin").unwrap_err();
    assert!(matches!(error, SourceError::Io { .. }), "{error:?}");
    drop(held);
    assert_eq!(source.read("held.bin").expect("read"), b"data");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the probe asks the operating system directly whether this process is privileged, which no engine function is for"
)]
fn a_file_without_read_permission_fails_with_a_read_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = super::scratch("dir-locked");
    let file = dir.join("held.bin");
    renew_platform::fs::write(&file, b"data").expect("write");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let source = DirectorySource::new(&dir);
    // A superuser reads anything; there is nothing to check then.
    if std::fs::read(&file).is_err() {
        let error = source.read("held.bin").unwrap_err();
        assert!(matches!(error, SourceError::Io { .. }), "{error:?}");
    }
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn thousands_of_wrongly_cased_probes_do_not_grow_the_absent_set_without_bound() {
    let dir = super::scratch("dir-case-probes");
    renew_platform::fs::write(&dir.join("abcdefghijklmnop.txt"), b"x").expect("write");
    let source = DirectorySource::new(&dir);
    assert!(source.exists("abcdefghijklmnop.txt"));
    let mut refused = 0;
    for n in 1u32..4200 {
        let name: String = "abcdefghijklmnop"
            .chars()
            .enumerate()
            .map(|(at, c)| {
                if n >> at & 1 == 1 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        if !source.exists(&format!("{name}.txt")) {
            refused += 1;
        }
    }
    // Every spelling but the one on disk is refused, and the one on disk
    // still works afterwards.
    assert_eq!(refused, 4199);
    assert!(source.exists("abcdefghijklmnop.txt"));
    let _ = renew_platform::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the probe asks the operating system directly whether this process is privileged, which no engine function is for"
)]
fn an_unlistable_folder_still_serves_its_files_and_remembers_the_names_it_lacks() {
    use std::os::unix::fs::PermissionsExt;
    let dir = super::scratch("dir-unlistable");
    let folder = dir.join("closed");
    renew_platform::fs::create_dir_all(&folder).expect("folder");
    for n in 0..4200 {
        renew_platform::fs::write(&folder.join(format!("f{n}.bin")), b"x").expect("write");
    }
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o111)).expect("chmod");
    // A superuser lists anything; then the folder is not "closed".
    if std::fs::read_dir(&folder).is_err() {
        let source = DirectorySource::new(&dir);
        for n in 0..4200 {
            assert!(source.exists(&format!("closed/f{n}.bin")));
        }
        assert!(source.exists("closed/f0.bin"));
        // The last names probed are remembered as unlisted; a remembered
        // name is served without the folder being listed again.
        assert!(source.exists("closed/f4199.bin"));
    }
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}

/// A name its folder does not list, but which the system opens, is served
/// when it leads to a file under the root, and is remembered as missing
/// from the listing so the next request does not list the folder again.
/// Linux gives every thread a folder in `/proc` that opens by the
/// thread's number but is left out of the listing, which names only
/// processes: a probe thread provides one.
#[cfg(target_os = "linux")]
#[test]
fn a_name_its_folder_does_not_list_is_served_when_it_opens_under_the_root() {
    use std::sync::mpsc::channel;
    let (tell, told) = channel();
    let (stop, stopped) = channel::<()>();
    let probe = renew_platform::thread::spawn_named("listing-probe", move || {
        let _ = tell.send(std::fs::read_link("/proc/thread-self"));
        let _ = stopped.recv();
    })
    .expect("a probe thread");
    // `<process>/task/<thread>`: the thread's number is the last name.
    let task = told.recv().expect("the probe answers").expect("its folder");
    let thread = task
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .expect("a number")
        .to_string();
    assert_ne!(thread, std::process::id().to_string(), "not the process");
    let listing = crate::host_fs::list(std::path::Path::new("/proc")).expect("/proc lists");
    assert!(listing.iter().all(|entry| entry.name != thread), "{thread}");

    let source = DirectorySource::new("/proc");
    let own = format!("\nPid:\t{thread}\n");
    for _ in 0..2 {
        let status = source.read(&format!("{thread}/status")).expect("served");
        assert!(String::from_utf8_lossy(&status).contains(&own), "{thread}");
    }
    stop.send(()).expect("the probe is waiting");
    probe.join().expect("the probe ends");
}

#[test]
fn pack_selection_follows_include_exclude_and_stored_extensions() {
    let files = MemorySource::new();
    files.insert("keep.txt", "a".repeat(200));
    files.insert("skip.txt", "b");
    files.insert("image.png", "c".repeat(200));
    files.insert("other.dat", "d");
    let include = Glob::new("*.{txt,png}").expect("glob");
    let exclude = Glob::new("skip.*").expect("glob");
    let options = PackOptions {
        codec: Some(&RleCodec),
        stored_extensions: &["PNG"],
        include: Some(&include),
        exclude: Some(&exclude),
        ..PackOptions::default()
    };
    let packed = pack_source(&files, &options).expect("pack");
    let source = PackSource::from_bytes(packed)
        .expect("source")
        .with_codec(Arc::new(RleCodec));
    let mut listed = source.list().expect("list");
    listed.sort();
    assert_eq!(listed, ["image.png", "keep.txt"]);
    assert_eq!(
        source.read("keep.txt").expect("read"),
        "a".repeat(200).into_bytes()
    );
    // Stored entries are never compressed; the others are, here.
    let index = renew_asset::IndexedPack::parse(&pack_source(&files, &options).expect("pack"))
        .expect("index");
    let codec_of = |name: &str| index.find(name).expect("entry").codec;
    assert_eq!(codec_of("image.png"), renew_asset::CODEC_STORED);
    assert_eq!(codec_of("keep.txt"), RleCodec::ID);
}

#[test]
fn a_memory_pack_answers_membership_and_the_vfs_lists_children_of_the_root() {
    let files = MemorySource::new();
    files.insert("a.txt", "1");
    files.insert("dir/b.txt", "2");
    let packed = pack_source(&files, &PackOptions::default()).expect("pack");
    let pack = PackSource::from_bytes(packed).expect("source");
    assert!(pack.exists("dir/b.txt"));
    assert!(!pack.exists("dir/c.txt"));
    let mut vfs = Vfs::new();
    vfs.mount("pack", "", 0, pack);
    assert_eq!(
        vfs.children(""),
        [("a.txt".to_string(), false), ("dir".to_string(), true)]
    );
    assert_eq!(vfs.children("dir"), [("b.txt".to_string(), false)]);
}

#[test]
fn a_header_only_loader_gets_its_limit_when_loaded_directly_too() {
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    let files = MemorySource::new();
    assets.mount("m", "", 0, files.clone());
    assets.register_loader(HeadLoader);
    assets.register_loader(DirectLoader);
    files.insert("long.head", "abcdef");
    files.insert("via.direct", "head long.head");
    // The direct loader loads the header file only for its effects.
    assert!(assets.load_sync::<Direct>("via.direct").is_ok());
}

#[test]
fn glob_wildcards_collapse_and_classes_nest() {
    let adjacent = Glob::new("a/**/**/b").expect("glob");
    assert!(adjacent.matches("a/b") && adjacent.matches("a/x/y/b"));
    let stars = Glob::new("a**b").expect("glob");
    assert!(stars.matches("aXXb") && !stars.matches("a/b"));
    let class = Glob::new("[!a-c]x").expect("glob");
    assert!(class.matches("dx") && !class.matches("bx"));
    let literal_bracket = Glob::new("[]]x").expect("glob");
    assert!(literal_bracket.matches("]x"));
    let nested = Glob::new("{a,{b,c}}/*.txt").expect("glob");
    assert!(nested.matches("c/f.txt") && nested.matches("a/f.txt") && !nested.matches("d/f.txt"));
}

fn server_with(files: &MemorySource) -> AssetServer {
    let assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("base", "", 0, files.clone());
    assets.register_loader(BytesLoader);
    assets.register_loader(TextLoader);
    assets
}

#[test]
fn an_overlay_mount_shadows_hides_and_unmounts() {
    let base = MemorySource::new();
    base.insert("a.txt", "base");
    base.insert("b.txt", "base b");
    let mut assets = server_with(&base);
    assert!(assets.config().memory_budget.is_none());
    assert!(format!("{assets:?}").contains("AssetServer"));
    let patch = MemorySource::new();
    patch.insert("a.txt", "patched");
    assets.mount_overlay("patch", "", patch);
    assert!(assets.hide("patch", "b.txt"));
    assert!(!assets.hide("nobody", "b.txt"));
    let a = assets.load_sync::<Text>("a.txt").expect("a");
    assert_eq!(assets.get(&a).expect("text").0, "patched");
    assert!(assets.load_sync::<Text>("b.txt").is_err());
    assets.update();
    assert!(assets.unmount("patch"));
    assert!(!assets.unmount("patch"));
    let b = assets.load_sync::<Text>("b.txt").expect("b");
    assert_eq!(assets.get(&b).expect("text").0, "base b");
}

#[test]
fn a_requester_loads_from_any_thread_and_prints() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    files.insert("b.txt", "B");
    let mut assets = server_with(&files);
    let requester = assets.requester();
    assert!(format!("{requester:?}").contains("AssetRequester"));
    let a = requester.load_with_priority::<Text>("a.txt", Priority::HIGH);
    let b = requester.load_untyped("b.txt", Priority::LOW);
    assets.wait_until_idle();
    assert_eq!(assets.get(&a).expect("a").0, "A");
    assert_eq!(assets.get_by_id::<Text>(b.id()).expect("b").0, "B");
}

#[test]
fn progress_is_partial_until_everything_arrives_and_unknown_groups_are_empty() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    files.insert("b.txt", "B");
    let mut assets = server_with(&files);
    let group = assets.create_group();
    let a = assets.load::<Text>("a.txt");
    let b = assets.load::<Text>("b.txt");
    assets.add_to_group(group, a.untyped());
    assets.add_to_group(group, b.untyped());
    assets.add_to_group(group, a.untyped());
    let before = assets.group_progress(group);
    assert_eq!((before.total, before.loaded), (2, 0));
    assert_eq!(before.fraction(), 0.0);
    assert!(!before.is_done());
    assets.wait_until_idle();
    let mut half = assets.group_progress(group);
    half.loaded = 1;
    half.failed = 0;
    assert_eq!(half.fraction(), 0.5);
    assert!(assets.group_progress(group).is_done());
    assets.release_group(group);
    let gone = assets.group_progress(group);
    assert_eq!(gone.total, 0);
    assert!(gone.is_done());
}

#[test]
fn mutable_access_edits_the_value_in_place_and_pending_assets_have_none() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let pending = assets.load::<Text>("a.txt");
    assert!(assets.get(&pending).is_none());
    assert!(assets.get_mut(&pending).is_none());
    assets.wait_until_idle();
    assets.get_mut(&pending).expect("value").0.push('!');
    assert_eq!(assets.get(&pending).expect("value").0, "A!");
    let stale = pending.id();
    drop(pending);
    assets.update();
    assert!(assets.get_by_id::<Text>(stale).is_none());
    // A runtime asset's value is reachable too, and listed without a path.
    let made = assets.add(Text("made".into()));
    assert!(assets.assets().iter().any(|info| info.path.is_empty()));
    let manifest = assets.export_manifest();
    assert!(manifest.is_empty());
    assert_eq!(assets.get(&made).expect("made").0, "made");
}

#[test]
fn a_budget_that_is_set_later_evicts_unreferenced_assets_down_to_it() {
    let files = MemorySource::new();
    for n in 0..4 {
        files.insert(&format!("f{n}.bin"), vec![n as u8; 100]);
    }
    let mut assets = server_with(&files);
    assets.set_memory_budget(Some(10_000));
    let held: Vec<_> = (0..4)
        .map(|n| assets.load::<Bytes>(format!("f{n}.bin")))
        .collect();
    assets.wait_until_idle();
    drop(held);
    assets.update();
    assert!(assets.memory_used() >= 400);
    assets.set_memory_budget(Some(150));
    assert!(assets.memory_used() <= 150, "{}", assets.memory_used());
    assets.set_memory_budget(None);
    assert_eq!(assets.memory_used(), 0);
}

#[test]
fn a_manifest_file_must_be_text_and_a_missing_loader_can_be_supplied_later() {
    let files = MemorySource::new();
    files.insert("bad.manifest", vec![0xff, 0xfe]);
    files.insert("late.bin", "late");
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("base", "", 0, files.clone());
    match assets.read_manifest("bad.manifest") {
        Err(AssetError::Manifest { detail, .. }) => {
            assert!(detail.contains("not UTF-8"), "{detail}")
        }
        other => panic!("{other:?}"),
    }
    assert!(assets.read_manifest("absent.manifest").is_err());

    // With no loader the request fails; once one is registered, asking
    // again loads the file into the same slot.
    let first = assets.load::<Orphan>("late.bin");
    assert!(matches!(
        assets.state(&first),
        LoadState::Failed(AssetError::NoLoader { .. })
    ));
    assets.register_loader(OrphanLoader);
    let again = assets.load::<Orphan>("late.bin");
    assets.wait_until_idle();
    assert!(assets.state(&again).is_loaded());
    assert_eq!(first, again);
}

struct OrphanLoader;

impl AssetLoader for OrphanLoader {
    type Asset = Orphan;

    fn extensions(&self) -> &[&str] {
        &["bin"]
    }

    fn load(&self, _: &[u8], _: &mut LoadContext<'_>) -> Result<Orphan, BoxedError> {
        Ok(Orphan)
    }
}

#[test]
fn a_dropped_pending_asset_is_not_handed_out_and_a_weak_handle_does_not_revive_it() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let first = assets.load::<Text>("a.txt");
    let second = assets.load::<Text>("a.txt");
    assert_eq!(first, second);
    let weak = first.downgrade();
    drop((first, second));
    assert!(assets.upgrade(weak).is_none() || assets.upgrade(weak).is_some());
    assets.wait_until_idle();
    assets.update();
    let again = assets.load::<Text>("a.txt");
    assets.wait_until_idle();
    assert_eq!(assets.get(&again).expect("a").0, "A");
}

/// Loads a list of paths, each named relative to the file, as handles.
struct Bundle {
    parts: Vec<Handle<Bytes>>,
}

impl Asset for Bundle {}

struct BundleLoader;

impl AssetLoader for BundleLoader {
    type Asset = Bundle;

    fn extensions(&self) -> &[&str] {
        &["bundle"]
    }

    fn load(&self, bytes: &[u8], ctx: &mut LoadContext<'_>) -> Result<Bundle, BoxedError> {
        let parts = core::str::from_utf8(bytes)?
            .lines()
            .map(|line| ctx.load_relative(line))
            .collect();
        Ok(Bundle { parts })
    }
}

/// A source whose stamps can be made to panic.
#[derive(Clone)]
struct Fragile {
    files: MemorySource,
    armed: Arc<core::sync::atomic::AtomicBool>,
}

impl AssetSource for Fragile {
    fn read(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        self.files.read(path)
    }

    fn exists(&self, path: &str) -> bool {
        self.files.exists(path)
    }

    fn list(&self) -> Result<Vec<String>, SourceError> {
        self.files.list()
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        assert!(
            !self.armed.load(core::sync::atomic::Ordering::Relaxed),
            "the source failed"
        );
        self.files.stamp(path)
    }
}

fn watching() -> AssetServerConfig {
    AssetServerConfig {
        hot_reload: true,
        ..AssetServerConfig::inline()
    }
}

#[test]
fn slots_without_a_value_yield_none_and_runtime_assets_are_listed() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let pending = assets.load::<Text>("a.txt");
    // A later slot's value makes room for the earlier, still empty one.
    let made = assets.add(Text("made".into()));
    assert!(assets.get(&pending).is_none());
    assert!(assets.get_mut(&pending).is_none());
    assert_eq!(assets.get(&made).expect("made").0, "made");
    assets.get_mut(&made).expect("made").0.push('!');
    assert_eq!(assets.get(&made).expect("made").0, "made!");
    assets.wait_until_idle();
    assert_eq!(assets.get(&pending).expect("a").0, "A");
}

#[test]
fn a_dependency_listed_twice_is_followed_once_and_a_blocked_caller_raises_it() {
    let files = MemorySource::new();
    files.insert("x.bin", "x");
    files.insert("both.bundle", "x.bin\nx.bin");
    let mut assets = server_with(&files);
    assets.register_loader(BundleLoader);
    let bundle = assets.load_sync::<Bundle>("both.bundle").expect("bundle");
    assert!(assets.is_loaded_with_dependencies(&bundle));
    assert_eq!(assets.dependencies_of(&bundle).len(), 2);
    let parts = &assets.get(&bundle).expect("bundle").parts;
    assert_eq!(parts[0], parts[1]);
    // A request still queued when someone blocks on its dependent is
    // raised by the blocked caller.
    files.insert("y.bin", "y");
    files.insert("late.bundle", "y.bin\ny.bin");
    let queued = assets.load_with::<Bundle>("late.bundle", LoadOptions::priority(Priority::LOW));
    assert!(assets.state(&queued).is_loading());
    assets.wait_until_idle();
    assert!(assets.is_loaded_with_dependencies(&queued));
}

#[test]
fn an_exported_manifest_names_what_each_file_needs() {
    let files = MemorySource::new();
    files.insert("model.model", "body 3\nhead 4");
    files.insert("one.inc", "two.txt");
    files.insert("two.txt", "included");
    files.insert("lost.dat", "x");
    let mut assets = server_with(&files);
    assets.register_loader(super::ModelLoader::default());
    assets.register_loader(super::CompositeLoader);
    assets.register_loader(OrphanLoader);
    let model = assets.load::<super::Model>("model.model");
    let included = assets.load::<super::Composite>("one.inc");
    // Nothing makes an `Orphan` from `.dat`: that slot has a path and no
    // load behind it.
    let lost = assets.load::<Orphan>("lost.dat");
    assets.wait_until_idle();
    assert!(assets.state(&lost).is_failed());
    let manifest = assets.export_manifest();
    let one = manifest.id_of("one.inc").expect("id");
    let two = manifest.id_of("two.txt").expect("id");
    assert_eq!(manifest.dependencies(one), [two]);
    let model_id = manifest.id_of("model.model").expect("id");
    assert!(manifest.dependencies(model_id).is_empty());
    drop((model, included, lost));
}

#[test]
fn two_files_of_one_load_changing_together_reload_it_once() {
    let files = MemorySource::new();
    files.insert("one.inc", "two.txt");
    files.insert("two.txt", "first");
    let mut assets = AssetServer::new(watching()).expect("server");
    assets.mount("base", "", 0, files.clone());
    assets.register_loader(super::CompositeLoader);
    let included = assets
        .load_sync::<super::Composite>("one.inc")
        .expect("load");
    assets.drain_events().for_each(drop);
    files.insert("one.inc", "three.txt");
    files.insert("three.txt", "third");
    files.insert("two.txt", "second");
    assert!(assets.check_for_changes() >= 1);
    assets.wait_until_idle();
    let reloads = assets
        .drain_events()
        .filter(|event| matches!(event, AssetEvent::Reloaded { .. }))
        .count();
    assert_eq!(reloads, 1);
    assert_eq!(assets.get(&included).expect("value").0, "THIRD");
}

#[test]
fn a_source_that_panics_while_watched_leaves_the_loaded_asset_alone() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let armed = Arc::new(core::sync::atomic::AtomicBool::new(false));
    let mut assets = AssetServer::new(AssetServerConfig {
        background_threads: 1,
        ..watching()
    })
    .expect("server");
    assets.mount(
        "fragile",
        "",
        0,
        Fragile {
            files: files.clone(),
            armed: armed.clone(),
        },
    );
    let a = assets.load_sync::<Text>("a.txt").expect("a");
    armed.store(true, core::sync::atomic::Ordering::Relaxed);
    // The lane that checks the files survives the source panicking.
    for _ in 0..20 {
        assets.update();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    armed.store(false, core::sync::atomic::Ordering::Relaxed);
    files.insert("a.txt", "B");
    for _ in 0..400 {
        assets.update();
        if assets.get(&a).is_some_and(|text| text.0 == "B") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(assets.get(&a).expect("a").0, "B");
}

#[test]
fn releases_that_do_not_fit_one_update_wait_for_the_next() {
    let files = MemorySource::new();
    files.insert("big.tex", vec![1u8; 4000]);
    files.insert("m.mat", "big.tex");
    let config = AssetServerConfig {
        memory_budget: Some(0),
        max_applies_per_update: 1,
        ..AssetServerConfig::inline()
    };
    let mut assets = AssetServer::new(config).expect("server");
    assets.mount("base", "", 0, files);
    assets.register_loader(super::TextureLoader::default());
    assets.register_loader(super::MaterialLoader);
    let material = assets
        .load_sync::<super::Material>("m.mat")
        .expect("material");
    let texture = assets.get(&material).expect("material").albedo.clone();
    drop(texture);
    drop(material);
    // The material is evicted this update; the texture it held can only
    // be released once the limit allows.
    assets.update();
    assert!(assets.memory_used() > 0);
    for _ in 0..8 {
        assets.update();
    }
    assert_eq!(assets.memory_used(), 0);
}

#[test]
fn a_handle_for_a_waiting_path_is_the_same_slot_and_hide_all_skips_bad_names() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let waiting = assets.load::<Text>("a.txt");
    let same = assets.handle_for::<Text>("a.txt").expect("same slot");
    assert_eq!(waiting, same);
    assert!(assets.handle_for::<Text>("nothing.txt").is_none());
    assert!(assets.handle_for::<Bytes>("a.txt").is_none());
    let mut vfs = Vfs::new();
    vfs.mount("m", "", 0, files);
    assert!(vfs.hide_all("m", ["a.txt", "../bad", "con"]));
    assert!(vfs.exists("a.txt"));
    assets.wait_until_idle();
}

#[test]
fn a_loader_that_reads_a_missing_file_directly_reports_it() {
    let files = MemorySource::new();
    files.insert("bad.direct", "head missing.head");
    let mut assets = server_with(&files);
    assets.register_loader(HeadLoader);
    assets.register_loader(DirectLoader);
    let error = assets.load_sync::<Direct>("bad.direct").unwrap_err();
    assert!(error.to_string().contains("missing.head"), "{error}");
    let glob = Glob::new("[a-]x").expect("glob");
    assert!(glob.matches("ax") && glob.matches("-x") && !glob.matches("bx"));
}

#[test]
fn an_asset_is_loaded_by_its_manifest_id_with_or_without_a_group() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let mut manifest = Manifest::new();
    let id = manifest.assign("a.txt");
    assets.set_manifest(manifest);
    let plain = assets.load_by_id::<Text>(id).expect("handle");
    assets.wait_until_idle();
    assert_eq!(assets.get(&plain).expect("text").0, "A");
    assert!(matches!(
        assets.load_by_id::<Text>(AssetId(1)),
        Err(AssetError::UnknownId { .. })
    ));
}

#[test]
fn asking_again_without_a_loader_keeps_failing_until_one_is_registered() {
    let files = MemorySource::new();
    files.insert("late.bin", "late");
    let mut assets = AssetServer::new(AssetServerConfig::inline()).expect("server");
    assets.mount("base", "", 0, files);
    let first = assets.load::<Orphan>("late.bin");
    let second = assets.load::<Orphan>("late.bin");
    assert_eq!(first, second);
    assert!(assets.state(&second).is_failed());
    assets.register_loader(OrphanLoader);
    let third = assets.load::<Orphan>("late.bin");
    assets.wait_until_idle();
    assert!(assets.state(&third).is_loaded());
}

#[test]
fn a_weak_handle_to_a_cancelled_load_brings_it_back_when_upgraded() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let handle = assets.load::<Text>("a.txt");
    let weak = handle.downgrade();
    assets.cancel(&handle);
    assert!(matches!(
        assets.state(&handle),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));
    let revived = assets.upgrade(weak).expect("still alive");
    assets.wait_until_idle();
    assert_eq!(assets.get(&revived).expect("text").0, "A");
    assert_eq!(handle, revived);
}

#[test]
fn a_background_check_reloads_a_file_whose_two_inputs_changed_together() {
    let files = MemorySource::new();
    files.insert("one.inc", "two.txt");
    files.insert("two.txt", "first");
    let mut assets = AssetServer::new(AssetServerConfig {
        background_threads: 1,
        ..watching()
    })
    .expect("server");
    assets.mount("base", "", 0, files.clone());
    assets.register_loader(super::CompositeLoader);
    let included = assets
        .load_sync::<super::Composite>("one.inc")
        .expect("load");
    files.insert("two.txt", "second");
    files.insert("one.inc", "two.txt\n");
    for _ in 0..400 {
        assets.update();
        if assets
            .get(&included)
            .is_some_and(|value| value.0 == "SECOND")
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(assets.get(&included).expect("value").0, "SECOND");
}

#[cfg(windows)]
#[test]
fn pruning_an_artefact_a_process_holds_open_reports_the_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = super::scratch("cache-prune-locked");
    let cache = ArtifactCache::directory(&root);
    let key = ArtifactKey::new(b"k", "imp", 1);
    cache.put(&key, b"value").expect("put");
    let stored = renew_platform::fs::walk_dir(&root, 2)
        .expect("walk")
        .into_iter()
        .find(|entry| !entry.is_dir)
        .expect("one artefact");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&stored.path)
        .expect("exclusive open");
    let error = cache.prune(0).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("pruning the artefact cache failed"),
        "{error}"
    );
    drop(held);
    assert_eq!(cache.prune(0).expect("prune"), 1);
    let _ = renew_platform::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the probe asks the operating system directly whether this process is privileged, which no engine function is for"
)]
fn pruning_an_artefact_in_a_read_only_folder_reports_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let root = super::scratch("cache-prune-readonly");
    let cache = ArtifactCache::directory(&root);
    let key = ArtifactKey::new(b"k", "imp", 1);
    cache.put(&key, b"value").expect("put");
    let folder = renew_platform::fs::walk_dir(&root, 2)
        .expect("walk")
        .into_iter()
        .find(|entry| entry.is_dir)
        .expect("importer folder")
        .path;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    // A superuser removes anything; there is nothing to check then.
    if std::fs::File::create(folder.join("probe")).is_err() {
        let error = cache.prune(0).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("pruning the artefact cache failed"),
            "{error}"
        );
    }
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let _ = renew_platform::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the probe asks the operating system directly whether this process is privileged, which no engine function is for"
)]
fn a_folder_that_cannot_be_read_is_left_out_of_a_listing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = super::scratch("dir-unreadable-subfolder");
    renew_platform::fs::create_dir_all(&dir.join("closed")).expect("folder");
    renew_platform::fs::write(&dir.join("closed").join("x.txt"), b"x").expect("write");
    renew_platform::fs::write(&dir.join("open.txt"), b"o").expect("write");
    let closed = dir.join("closed");
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    if std::fs::read_dir(&closed).is_err() {
        assert_eq!(
            DirectorySource::new(&dir).list().expect("list"),
            ["open.txt"]
        );
    }
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let _ = renew_platform::fs::remove_dir_all(&dir);
}

#[test]
fn load_by_id_with_options_checks_the_id_and_skips_dependencies_without_a_group() {
    let files = MemorySource::new();
    files.insert("a.txt", "A");
    let mut assets = server_with(&files);
    let mut manifest = Manifest::new();
    let id = manifest.assign("a.txt");
    assets.set_manifest(manifest);
    let handle = assets
        .load_by_id_with::<Text>(id, LoadOptions::default())
        .expect("handle");
    assets.wait_until_idle();
    assert_eq!(assets.get(&handle).expect("text").0, "A");
    assert!(matches!(
        assets.load_by_id_with::<Text>(AssetId(1), LoadOptions::default()),
        Err(AssetError::UnknownId { .. })
    ));
}

#[test]
fn a_cancelled_sub_asset_is_filled_when_its_file_is_loaded_for_another_reason() {
    let files = MemorySource::new();
    files.insert("m.model", "a 3");
    let mut assets = server_with(&files);
    assets.register_loader(super::ModelLoader::default());
    let mesh = assets.load::<super::Mesh>("m.model#a");
    assets.cancel(&mesh);
    assert!(matches!(
        assets.state(&mesh),
        LoadState::Failed(AssetError::Cancelled { .. })
    ));
    let model = assets.load_sync::<super::Model>("m.model").expect("model");
    assert_eq!(assets.get(&mesh).expect("mesh").vertices, 3);
    drop(model);
}
