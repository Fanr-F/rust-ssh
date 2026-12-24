//! One-time import of data from the legacy `~/.ssh-cli` directory.
//!
//! Only known application data files are copied (`config.json` and
//! `known_hosts.json`). Existing files in the new directory are never
//! overwritten, and the legacy directory is left intact so an older client or
//! a manual rollback still works. Migration is idempotent: once the target
//! files exist, later launches are a no-op.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::logging::{log_info, log_warn};

use super::config::write_private_file_atomic;
use super::paths::{config_dir, legacy_config_dir, CONFIG_FILE_NAME, KNOWN_HOSTS_FILE_NAME};

const MIGRATED_FILES: [&str; 2] = [CONFIG_FILE_NAME, KNOWN_HOSTS_FILE_NAME];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    pub migrated: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl MigrationReport {
    pub fn is_empty(&self) -> bool {
        self.migrated.is_empty() && self.errors.is_empty()
    }
}

/// Run legacy-directory migration for the default data directory.
///
/// Skipped when `RUST_SSH_DATA_DIR` overrides the data directory, so tests and
/// portable setups never pull in the real user's `~/.ssh-cli` data.
pub fn migrate_legacy_data_if_needed() -> MigrationReport {
    let overridden = std::env::var_os("RUST_SSH_DATA_DIR").is_some_and(|v| !v.is_empty());
    if overridden {
        return MigrationReport::default();
    }

    let report = migrate_legacy_data_between(&legacy_config_dir(), &config_dir());
    if !report.migrated.is_empty() {
        let names: Vec<String> = report
            .migrated
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string())
            })
            .collect();
        log_info(
            "storage",
            &format!(
                "Migrated legacy data from {} to {}: {}",
                legacy_config_dir().display(),
                config_dir().display(),
                names.join(", ")
            ),
        );
    }
    for error in &report.errors {
        log_warn("storage", error);
    }
    report
}

/// Copy missing data files from `legacy_dir` into `target_dir`.
///
/// Each file is written atomically with private permissions. Missing legacy
/// files are skipped silently; an existing destination file is never replaced.
pub fn migrate_legacy_data_between(legacy_dir: &Path, target_dir: &Path) -> MigrationReport {
    let mut report = MigrationReport::default();
    for name in MIGRATED_FILES {
        let source = legacy_dir.join(name);
        let target = target_dir.join(name);
        match fs::read_to_string(&source) {
            Ok(contents) => {
                if target.exists() {
                    continue;
                }
                match write_private_file_atomic(&target, &contents) {
                    Ok(()) => report.migrated.push(target),
                    Err(err) => report.errors.push(format!(
                        "Could not migrate {} to {}: {err}",
                        source.display(),
                        target.display()
                    )),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => report.errors.push(format!(
                "Could not read legacy file {}: {err}",
                source.display()
            )),
        }
    }
    report
}
