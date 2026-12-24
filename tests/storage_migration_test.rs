use std::fs;

use rust_ssh::storage::migration::migrate_legacy_data_between;
use rust_ssh::storage::paths::CONFIG_DIR_NAME;

#[test]
fn config_dir_name_is_rust_ssh() {
    assert_eq!(CONFIG_DIR_NAME, ".rust-ssh");
}

#[test]
fn migrates_known_files_and_leaves_legacy_directory_intact() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join(".ssh-cli");
    let target = root.path().join(".rust-ssh");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("config.json"), r#"[{"id":"c1"}]"#).unwrap();
    fs::write(legacy.join("known_hosts.json"), r#"{"hosts":{}}"#).unwrap();
    fs::write(legacy.join("rust-ssh.log"), "old log").unwrap();

    let report = migrate_legacy_data_between(&legacy, &target);

    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.migrated.len(), 2);
    assert_eq!(
        fs::read_to_string(target.join("config.json")).unwrap(),
        r#"[{"id":"c1"}]"#
    );
    assert_eq!(
        fs::read_to_string(target.join("known_hosts.json")).unwrap(),
        r#"{"hosts":{}}"#
    );
    // Logs are not part of the migration.
    assert!(!target.join("rust-ssh.log").exists());
    // Legacy files are copied, not moved/deleted.
    assert_eq!(
        fs::read_to_string(legacy.join("config.json")).unwrap(),
        r#"[{"id":"c1"}]"#
    );
}

#[test]
fn never_overwrites_existing_destination_files() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join(".ssh-cli");
    let target = root.path().join(".rust-ssh");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(legacy.join("config.json"), "legacy config").unwrap();
    fs::write(legacy.join("known_hosts.json"), "legacy hosts").unwrap();
    fs::write(target.join("config.json"), "new config").unwrap();

    let report = migrate_legacy_data_between(&legacy, &target);

    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.migrated, vec![target.join("known_hosts.json")]);
    assert_eq!(
        fs::read_to_string(target.join("config.json")).unwrap(),
        "new config"
    );
    assert_eq!(
        fs::read_to_string(target.join("known_hosts.json")).unwrap(),
        "legacy hosts"
    );
}

#[test]
fn missing_legacy_files_are_skipped_silently() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join(".ssh-cli");
    let target = root.path().join(".rust-ssh");

    let report = migrate_legacy_data_between(&legacy, &target);

    assert!(report.migrated.is_empty());
    assert!(report.errors.is_empty());
    assert!(!target.exists());
}

#[test]
fn migration_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let legacy = root.path().join(".ssh-cli");
    let target = root.path().join(".rust-ssh");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("config.json"), "legacy config").unwrap();

    let first = migrate_legacy_data_between(&legacy, &target);
    let second = migrate_legacy_data_between(&legacy, &target);

    assert_eq!(first.migrated, vec![target.join("config.json")]);
    assert!(second.migrated.is_empty());
    assert!(second.errors.is_empty());
}
