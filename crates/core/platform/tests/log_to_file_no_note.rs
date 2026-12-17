//! The file-logging installer without an opening note, in its own process
//! (the sink slot is process-wide and may be filled once, so each shape of
//! installation needs a binary of its own).

/// With no note, installing still succeeds, the file exists and is empty
/// until something is reported, and a later record reaches it.
#[test]
fn installing_without_a_note_writes_nothing_until_a_record_arrives() {
    let path = std::env::temp_dir().join("renew-platform-log-to-file-no-note.log");
    let _ = std::fs::remove_file(&path);

    renew_platform::diag::log_to_file(Some(&path), None).expect("a writable path installs");
    let before = std::fs::read_to_string(&path).expect("the installer created the file");
    assert_eq!(before, "", "no note was given, so nothing is written yet");

    renew_diag::error!(target: "quiet", "first record {}", 1);
    let after = std::fs::read_to_string(&path).expect("readable");
    assert!(after.contains("ERROR quiet: first record 1"), "{after:?}");

    let _ = std::fs::remove_file(&path);
}

/// No path means no logging, and no error.
#[test]
fn no_path_installs_nothing_and_succeeds() {
    let none: Option<std::path::PathBuf> = None;
    assert!(renew_platform::diag::log_to_file(none, Some("ignored")).is_ok());
}
