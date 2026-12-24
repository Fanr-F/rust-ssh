use std::fs;
use std::path::Path;

use rust_ssh::sftp::file_list::{
    format_file_line, format_size, format_time, parse_attrib_line, read_local_dir,
    read_local_dir_blocking, sort_file_items,
};
use rust_ssh::sftp::types::FileItem;

fn item(name: &str, is_directory: bool, size: u64, mtime: i64) -> FileItem {
    FileItem {
        name: name.to_string(),
        is_directory,
        is_file: !is_directory,
        is_symlink: false,
        size,
        mode: 0,
        mtime,
        longname: String::new(),
    }
}

#[test]
fn formats_sizes_with_stable_units() {
    assert_eq!(format_size(0), "0B");
    assert_eq!(format_size(1), "1B");
    assert_eq!(format_size(1023), "1023B");
    assert_eq!(format_size(1024), "1.0K");
    assert_eq!(format_size(1536), "1.5K");
    assert_eq!(format_size(1024 * 1024), "1.0M");
    assert_eq!(format_size(1024 * 1024 * 1024), "1.0G");
    assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0G");
}

#[test]
fn formats_timestamps_as_month_day_hour_minute() {
    let formatted = format_time(0);
    assert_eq!(formatted.len(), 11);
    assert_eq!(&formatted[2..3], "-");
    assert_eq!(&formatted[5..6], " ");
    assert_eq!(&formatted[8..9], ":");
    assert!(formatted[..2].chars().all(|c| c.is_ascii_digit()));
    assert!(formatted[3..5].chars().all(|c| c.is_ascii_digit()));
    assert!(formatted[6..8].chars().all(|c| c.is_ascii_digit()));
    assert!(formatted[9..].chars().all(|c| c.is_ascii_digit()));
}

#[test]
fn sorts_directories_before_files_then_case_insensitively() {
    let mut items = vec![
        item("b.txt", false, 0, 0),
        item("z-dir", true, 0, 0),
        item("a.txt", false, 0, 0),
        item("a-dir", true, 0, 0),
    ];
    sort_file_items(&mut items);
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["a-dir", "z-dir", "a.txt", "b.txt"]);

    let mut mixed = vec![
        item("b.txt", false, 0, 0),
        item("A.txt", false, 0, 0),
        item("a.txt", false, 0, 0),
    ];
    sort_file_items(&mut mixed);
    let names: Vec<&str> = mixed.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, vec!["A.txt", "a.txt", "b.txt"]);
}

#[test]
fn renders_directory_and_file_rows() {
    assert_eq!(format_file_line(&item("src", true, 0, 0)), " /src ");
    assert_eq!(
        format_file_line(&item("a.txt", false, 1024, 0)),
        "  a.txt     1.0K "
    );
    let with_time = format_file_line(&item("a.txt", false, 1024, 0));
    assert_eq!(with_time, "  a.txt     1.0K ");

    let timed = format_file_line(&item("a.txt", false, 10, 1_700_000_000));
    assert!(timed.starts_with("  a.txt      10B "));
    assert_eq!(timed.len(), "  a.txt      10B MM-DD HH:mm ".len());

    let dir_timed = format_file_line(&item("docs", true, 0, 1_700_000_000));
    assert!(dir_timed.starts_with(" /docs "));
    assert_eq!(dir_timed.len(), " /docs MM-DD HH:mm ".len());
}

#[tokio::test]
async fn reads_local_directory_entries_and_classifies_directories() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("file.txt"), "hello").unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();

    let entries = read_local_dir(&dir.path().to_string_lossy(), false)
        .await
        .unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["nested", "file.txt"]);
    assert!(entries[0].is_directory);
    assert!(!entries[0].is_file);
    assert!(entries[1].is_file);
    assert_eq!(entries[1].size, 5);
    assert!(entries[1].mtime > 0);

    let blocking = read_local_dir_blocking(&dir.path().to_string_lossy(), false).unwrap();
    assert_eq!(
        blocking.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        vec!["nested", "file.txt"]
    );
}

#[tokio::test]
async fn missing_local_directory_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");
    assert!(read_local_dir(&missing.to_string_lossy(), false)
        .await
        .is_err());
}

#[tokio::test]
async fn keeps_entries_whose_stat_fails_for_dangling_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("dangling");
    let target = dir.path().join("missing-target");

    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(&target, &link);

    if created.is_err() {
        // Creating symlinks can require extra privileges on Windows.
        return;
    }

    let entries = read_local_dir(&dir.path().to_string_lossy(), false)
        .await
        .unwrap();
    let dangling = entries.iter().find(|e| e.name == "dangling").unwrap();
    assert!(dangling.is_symlink);
    assert!(!dangling.is_directory);
    assert!(!dangling.is_file);
}

#[tokio::test]
async fn local_symlink_to_directory_is_classified_as_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("target-dir")).unwrap();
    let link = dir.path().join("a-link");
    let target = dir.path().join("target-dir");

    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_dir(&target, &link);
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(&target, &link);
    if created.is_err() {
        return;
    }

    let entries = read_local_dir(&dir.path().to_string_lossy(), false)
        .await
        .unwrap();
    let linked = entries.iter().find(|e| e.name == "a-link").unwrap();
    assert!(linked.is_symlink);
    assert!(linked.is_directory);
    // Directories sort before files -> the link appears before nothing else
    // and after "target-dir" only if it is named later; here it comes first.
    assert_eq!(entries[0].name, "a-link");
}

#[test]
fn parses_attrib_lines_without_confusing_drive_letters_for_system_flag() {
    assert_eq!(
        parse_attrib_line("A    S            C:\\dir\\pagefile.sys"),
        Some(("pagefile.sys".to_string(), true))
    );
    assert_eq!(
        parse_attrib_line("A                 S:\\dir\\normal.txt"),
        Some(("normal.txt".to_string(), false))
    );
    assert_eq!(
        parse_attrib_line("     R     H      \\\\server\\share\\hidden.txt"),
        Some(("hidden.txt".to_string(), false))
    );
    assert_eq!(parse_attrib_line(""), None);
    assert_eq!(parse_attrib_line("garbage"), None);
    assert_eq!(
        parse_attrib_line("   A   S   C:\\dir\\"),
        Some(("dir".to_string(), true))
    );
}

#[cfg(windows)]
#[tokio::test]
async fn hides_windows_system_files_by_default_and_can_show_them() {
    use std::process::Command;

    let dir = tempfile::tempdir().unwrap();
    let system_file = dir.path().join("system-file.dat");
    let normal_file = dir.path().join("normal.txt");
    fs::write(&system_file, "sys").unwrap();
    fs::write(&normal_file, "normal").unwrap();

    let status = Command::new("attrib").arg("+s").arg(&system_file).status();
    if status.map(|s| !s.success()).unwrap_or(true) {
        // attrib unavailable: skip the attribute-dependent assertion.
        return;
    }

    let hidden = read_local_dir(&dir.path().to_string_lossy(), true)
        .await
        .unwrap();
    let names: Vec<&str> = hidden.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["normal.txt"]);

    let shown = read_local_dir(&dir.path().to_string_lossy(), false)
        .await
        .unwrap();
    let names: Vec<&str> = shown.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["normal.txt", "system-file.dat"]);

    let blocking = read_local_dir_blocking(&dir.path().to_string_lossy(), true).unwrap();
    assert_eq!(blocking.len(), 1);
    assert_eq!(blocking[0].name, "normal.txt");
    let _ = Path::new(&dir.path());
}
