use std::fs;

use rust_ssh::storage::config::{read_private_file, write_private_file_atomic};

#[test]
fn read_private_file_returns_none_for_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.json");
    assert_eq!(read_private_file(&missing).unwrap(), None);
}

#[test]
fn write_private_file_atomic_writes_and_replaces_without_temp_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");

    write_private_file_atomic(&file, "first").unwrap();
    assert_eq!(read_private_file(&file).unwrap().as_deref(), Some("first"));

    write_private_file_atomic(&file, "second").unwrap();
    assert_eq!(read_private_file(&file).unwrap().as_deref(), Some("second"));

    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(names, vec!["config.json"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn write_private_file_atomic_creates_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("nested").join("deep").join("config.json");
    write_private_file_atomic(&file, "data").unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "data");
}

#[test]
fn failed_atomic_write_cleans_temp_file_and_leaves_destination_untouched() {
    let dir = tempfile::tempdir().unwrap();
    // Destination is a directory, so rename over it fails.
    let dest = dir.path().join("config.json");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("keep.txt"), "keep").unwrap();

    let err = write_private_file_atomic(&dest, "new contents").unwrap_err();
    assert!(err.kind() != std::io::ErrorKind::NotFound);

    // Directory contents are untouched and no temp sibling was left behind.
    assert_eq!(fs::read_to_string(dest.join("keep.txt")).unwrap(), "keep");
    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["config.json"]);
}
