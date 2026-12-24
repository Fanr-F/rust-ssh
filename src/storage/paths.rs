use std::path::PathBuf;

/// Directory name shared with the original TypeScript client for seamless
/// migration of `config.json`, `known_hosts.json` and keychain entries.
pub const CONFIG_DIR_NAME: &str = ".rust-ssh";
/// Legacy data directory used by the original TypeScript client and earlier
/// rust-ssh versions. Migrated once into [`CONFIG_DIR_NAME`].
pub const LEGACY_CONFIG_DIR_NAME: &str = ".ssh-cli";
pub const CONFIG_FILE_NAME: &str = "config.json";
pub const KNOWN_HOSTS_FILE_NAME: &str = "known_hosts.json";
pub const LOG_FILE_NAME: &str = "rust-ssh.log";

/// Base data directory. Defaults to `~/.rust-ssh`.
/// `RUST_SSH_DATA_DIR` is an escape hatch for tests and portable setups.
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUST_SSH_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    home_dir().join(CONFIG_DIR_NAME)
}

/// Legacy data directory (`~/.ssh-cli`) read during one-time migration.
pub fn legacy_config_dir() -> PathBuf {
    home_dir().join(LEGACY_CONFIG_DIR_NAME)
}

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    config_dir().join(CONFIG_FILE_NAME)
}

pub fn known_hosts_path() -> PathBuf {
    config_dir().join(KNOWN_HOSTS_FILE_NAME)
}

pub fn log_path() -> PathBuf {
    config_dir().join(LOG_FILE_NAME)
}
