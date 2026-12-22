use std::path::PathBuf;

/// Cargo saves the original manifest beside the normalized one in a
/// packaged crate. Only that distribution uses the bundled seed snapshot.
/// A checkout always exercises the live corpus, including new fuzz finds,
/// and a missing workspace corpus remains a test failure.
pub fn corpus_dir() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if root.join("Cargo.toml.orig").is_file() {
        root.join("tests/fixtures/png_decode")
    } else {
        root.join("../../fuzz/corpus/png_decode")
    }
}
