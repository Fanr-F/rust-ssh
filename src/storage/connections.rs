//! Connection metadata store with keychain-backed secrets.
//!
//! Behavior mirrors the original `ConnectionStore`:
//! - `load()` fails closed on corrupt config (never silently returns `[]`);
//! - legacy plaintext credentials are migrated once and stripped on success;
//! - secret updates are staged before the config write and rolled back if the
//!   write fails;
//! - removing a connection deletes its keychain entries (failure is a warning,
//!   never a rollback of the committed config).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use crate::logging::{log_info, log_warn};
use crate::types::{now_iso, AuthType, ConnectionConfig};

use super::config::{read_private_file, write_private_file_atomic};
use super::credentials::{
    CredentialError, CredentialKind, CredentialStore, KeyringCredentialStore,
};
use super::paths::config_path;
use super::schema::{has_stored_secrets, parse_connections, serialize_connections, strip_secrets};

pub type ReadFileFn = Arc<dyn Fn(&Path) -> std::io::Result<Option<String>> + Send + Sync>;
pub type WriteFileFn = Arc<dyn Fn(&Path, &str) -> std::io::Result<()> + Send + Sync>;

/// Options for constructing a `ConnectionStore`. Tests inject a temp path,
/// in-memory credentials and a failing writer where needed.
pub struct StoreOptions {
    pub config_path: PathBuf,
    pub read_file: ReadFileFn,
    pub write_file: WriteFileFn,
    pub credentials: Arc<dyn CredentialStore>,
}

impl StoreOptions {
    pub fn at(config_path: impl Into<PathBuf>) -> Self {
        Self {
            config_path: config_path.into(),
            read_file: Arc::new(read_private_file),
            write_file: Arc::new(write_private_file_atomic),
            credentials: Arc::new(KeyringCredentialStore::new()),
        }
    }

    pub fn with_credentials(mut self, credentials: Arc<dyn CredentialStore>) -> Self {
        self.credentials = credentials;
        self
    }

    pub fn with_write_file<F>(mut self, write_file: F) -> Self
    where
        F: Fn(&Path, &str) -> std::io::Result<()> + Send + Sync + 'static,
    {
        self.write_file = Arc::new(write_file);
        self
    }
}

/// Partial update for `ConnectionStore::update`.
///
/// Secret fields are double options so callers can distinguish "leave alone"
/// (`None`) from "set/clear" (`Some(value)` / `Some(None)`).
#[derive(Clone, Debug, Default)]
pub struct ConnectionUpdate {
    pub name: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub auth_type: Option<AuthType>,
    pub private_key_path: Option<Option<String>>,
    pub passphrase: Option<Option<String>>,
    pub password: Option<Option<String>>,
    pub created_at: Option<String>,
    pub last_connected_at: Option<Option<String>>,
}

impl ConnectionUpdate {
    pub fn with_password(password: Option<String>) -> Self {
        Self {
            password: Some(password),
            ..Self::default()
        }
    }

    pub fn with_auth_type(auth_type: AuthType) -> Self {
        Self {
            auth_type: Some(auth_type),
            ..Self::default()
        }
    }

    pub fn with_last_connected_at(timestamp: impl Into<String>) -> Self {
        Self {
            last_connected_at: Some(Some(timestamp.into())),
            ..Self::default()
        }
    }

    fn apply_to(&self, target: &mut ConnectionConfig) {
        if let Some(v) = &self.name {
            target.name = v.clone();
        }
        if let Some(v) = &self.host {
            target.host = v.clone();
        }
        if let Some(v) = self.port {
            target.port = v;
        }
        if let Some(v) = &self.username {
            target.username = v.clone();
        }
        if let Some(v) = self.auth_type {
            target.auth_type = v;
        }
        if let Some(v) = &self.private_key_path {
            target.private_key_path = v.clone();
        }
        if let Some(v) = &self.passphrase {
            target.passphrase = v.clone().filter(|s| !s.is_empty());
        }
        if let Some(v) = &self.password {
            target.password = v.clone().filter(|s| !s.is_empty());
        }
        if let Some(v) = &self.created_at {
            target.created_at = v.clone();
        }
        if let Some(v) = &self.last_connected_at {
            target.last_connected_at = v.clone();
        }
    }
}

#[derive(Clone, Debug)]
enum SecretSnapshot {
    Known(Option<String>),
    Unknown,
}

impl SecretSnapshot {
    fn value(&self) -> Option<Option<&str>> {
        match self {
            SecretSnapshot::Known(v) => Some(v.as_deref()),
            SecretSnapshot::Unknown => None,
        }
    }
}

#[derive(Default)]
struct SecretFields {
    password: bool,
    passphrase: bool,
}

pub struct ConnectionStore {
    config_path: PathBuf,
    read_file: ReadFileFn,
    write_file: WriteFileFn,
    credentials: Arc<dyn CredentialStore>,
    op_lock: Mutex<()>,
    migration_checked: AtomicBool,
}

impl ConnectionStore {
    pub fn new(options: StoreOptions) -> Self {
        Self {
            config_path: options.config_path,
            read_file: options.read_file,
            write_file: options.write_file,
            credentials: options.credentials,
            op_lock: Mutex::new(()),
            migration_checked: AtomicBool::new(false),
        }
    }

    pub fn with_defaults() -> Self {
        Self::new(StoreOptions::at(config_path()))
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Load all connections, running the one-time legacy secret migration.
    pub fn load(&self) -> Result<Vec<ConnectionConfig>, String> {
        let _guard = self.lock();
        self.load_locked()
    }

    fn load_locked(&self) -> Result<Vec<ConnectionConfig>, String> {
        if !self.migration_checked.load(Ordering::SeqCst) {
            let connections = self.read_connections()?;
            self.migrate_legacy_secrets(&connections);
            self.migration_checked.store(true, Ordering::SeqCst);
        }
        self.read_connections()
    }

    fn read_connections(&self) -> Result<Vec<ConnectionConfig>, String> {
        let path = &self.config_path;
        let raw = (self.read_file)(path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let Some(raw) = raw else {
            return Ok(Vec::new());
        };
        parse_connections(&raw).map_err(|e| format!("Could not load {}: {e}", path.display()))
    }

    fn write_connections(&self, connections: &[ConnectionConfig]) -> Result<(), String> {
        let serialized = serialize_connections(connections).map_err(|e| e.to_string())?;
        (self.write_file)(&self.config_path, &serialized)
            .map_err(|e| format!("Could not write {}: {e}", self.config_path.display()))
    }

    fn migrate_legacy_secrets(&self, connections: &[ConnectionConfig]) {
        if !connections.iter().any(has_stored_secrets) {
            return;
        }
        let result = (|| -> Result<usize, String> {
            let mut count = 0usize;
            for connection in connections {
                if let Some(password) = &connection.password {
                    self.credentials
                        .set(&connection.id, CredentialKind::Password, Some(password))
                        .map_err(|e| e.to_string())?;
                    count += 1;
                }
                if let Some(passphrase) = &connection.passphrase {
                    self.credentials
                        .set(&connection.id, CredentialKind::Passphrase, Some(passphrase))
                        .map_err(|e| e.to_string())?;
                    count += 1;
                }
            }
            let stripped: Vec<ConnectionConfig> = connections.iter().map(strip_secrets).collect();
            self.write_connections(&stripped)?;
            Ok(count)
        })();
        match result {
            Ok(count) => log_info(
                "storage",
                &format!("Migrated {count} credential(s) to the OS keychain"),
            ),
            Err(reason) => log_warn(
                "storage",
                &format!("Could not migrate legacy credentials; config left unchanged: {reason}"),
            ),
        }
    }

    /// Save metadata only. Credentials are updated by add/update so a plain
    /// metadata save cannot accidentally delete existing keychain entries.
    pub fn save(&self, connections: &[ConnectionConfig]) -> Result<(), String> {
        let _guard = self.lock();
        self.write_connections(connections)
    }

    pub fn add(&self, connection: ConnectionConfig) -> Result<(), String> {
        let _guard = self.lock();
        let mut connections = self.load_locked()?;

        let mut new_conn = connection;
        if new_conn.id.is_empty() {
            new_conn.id = Uuid::new_v4().to_string();
        }
        if new_conn.created_at.is_empty() {
            new_conn.created_at = now_iso();
        }
        let new_id = new_conn.id.clone();

        let fields = SecretFields {
            password: true,
            passphrase: true,
        };
        let result = (|| -> Result<Vec<CredentialKind>, String> {
            let to_clear = self.stage_secrets(&new_conn, &fields)?;
            connections.push(new_conn.clone());
            self.write_connections(&connections)?;
            Ok(to_clear)
        })();

        match result {
            Ok(to_clear) => {
                self.clear_secrets_best_effort(&new_id, &to_clear);
                Ok(())
            }
            Err(err) => {
                if let Err(cleanup_err) = self.credentials.delete_all(&new_id) {
                    log_warn(
                        "storage",
                        &format!("Could not clean up credentials for {new_id}: {cleanup_err}"),
                    );
                }
                Err(err)
            }
        }
    }

    pub fn update(&self, id: &str, updates: ConnectionUpdate) -> Result<(), String> {
        let _guard = self.lock();
        let mut connections = self.load_locked()?;
        let Some(index) = connections.iter().position(|c| c.id == id) else {
            return Err(format!("Connection not found: {id}"));
        };
        let previous = connections[index].clone();
        let mut next = previous.clone();
        updates.apply_to(&mut next);
        next.id = id.to_string();

        let auth_changed = updates
            .auth_type
            .is_some_and(|auth| auth != previous.auth_type);
        let fields = SecretFields {
            password: auth_changed || updates.password.is_some(),
            passphrase: auth_changed || updates.passphrase.is_some(),
        };

        let password_snapshot = self.snapshot_secret(id, CredentialKind::Password, fields.password);
        let passphrase_snapshot =
            self.snapshot_secret(id, CredentialKind::Passphrase, fields.passphrase);

        let result = (|| -> Result<Vec<CredentialKind>, String> {
            let to_clear = self.stage_secrets(&next, &fields)?;
            connections[index] = strip_secrets(&next);
            self.write_connections(&connections)?;
            Ok(to_clear)
        })();

        match result {
            Ok(to_clear) => {
                self.clear_secrets_best_effort(id, &to_clear);
                Ok(())
            }
            Err(err) => {
                self.restore_secret(id, CredentialKind::Password, &password_snapshot);
                self.restore_secret(id, CredentialKind::Passphrase, &passphrase_snapshot);
                Err(err)
            }
        }
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let _guard = self.lock();
        let connections = self.load_locked()?;
        let filtered: Vec<ConnectionConfig> =
            connections.iter().filter(|c| c.id != id).cloned().collect();
        if filtered.len() == connections.len() {
            return Err(format!("Connection not found: {id}"));
        }
        self.write_connections(&filtered)?;
        if let Err(err) = self.credentials.delete_all(id) {
            log_warn(
                "storage",
                &format!("Could not delete credentials for {id}: {err}"),
            );
        }
        Ok(())
    }

    pub fn get_by_id(&self, id: &str) -> Result<Option<ConnectionConfig>, String> {
        Ok(self.load()?.into_iter().find(|c| c.id == id))
    }

    pub fn get_all(&self) -> Result<Vec<ConnectionConfig>, String> {
        self.load()
    }

    /// Return a copy with credentials loaded from the OS keychain.
    ///
    /// For password auth a missing password is fatal unless `require_password`
    /// is `false` (used when opening the edit form). Key passphrase errors are
    /// logged and ignored so the key can still be tried as-is.
    pub fn with_credentials(
        &self,
        connection: &ConnectionConfig,
        require_password: bool,
    ) -> Result<ConnectionConfig, String> {
        let mut result = connection.clone();

        if connection.auth_type == AuthType::Password && result.password.is_none() {
            match self
                .credentials
                .get(&connection.id, CredentialKind::Password)
            {
                Ok(Some(password)) => result.password = Some(password),
                Ok(None) => {
                    if require_password {
                        return Err(format!("No password is stored for \"{}\"", connection.name));
                    }
                }
                Err(err) => {
                    if require_password {
                        return Err(format!(
                            "Could not read the password from the OS keychain: {err}"
                        ));
                    }
                    log_warn(
                        "storage",
                        &format!("Could not read credentials for {}: {err}", connection.id),
                    );
                }
            }
        }

        if connection.auth_type == AuthType::Key && result.passphrase.is_none() {
            match self
                .credentials
                .get(&connection.id, CredentialKind::Passphrase)
            {
                Ok(Some(passphrase)) => result.passphrase = Some(passphrase),
                Ok(None) => {}
                Err(err) => {
                    log_warn(
                        "storage",
                        &format!("Could not read credentials for {}: {err}", connection.id),
                    );
                }
            }
        }

        Ok(result)
    }

    fn stage_secrets(
        &self,
        connection: &ConnectionConfig,
        fields: &SecretFields,
    ) -> Result<Vec<CredentialKind>, String> {
        let mut to_clear = Vec::new();
        if fields.password {
            if connection.auth_type == AuthType::Password && connection.password.is_some() {
                self.credentials
                    .set(
                        &connection.id,
                        CredentialKind::Password,
                        connection.password.as_deref(),
                    )
                    .map_err(|e| e.to_string())?;
            } else {
                to_clear.push(CredentialKind::Password);
            }
        }
        if fields.passphrase {
            if connection.auth_type == AuthType::Key && connection.passphrase.is_some() {
                self.credentials
                    .set(
                        &connection.id,
                        CredentialKind::Passphrase,
                        connection.passphrase.as_deref(),
                    )
                    .map_err(|e| e.to_string())?;
            } else {
                to_clear.push(CredentialKind::Passphrase);
            }
        }
        Ok(to_clear)
    }

    fn clear_secrets_best_effort(&self, id: &str, kinds: &[CredentialKind]) {
        for kind in kinds {
            if let Err(err) = self.credentials.set(id, *kind, None) {
                log_warn(
                    "storage",
                    &format!(
                        "Could not clear credential {} for {id}: {err}",
                        kind.as_str()
                    ),
                );
            }
        }
    }

    fn snapshot_secret(&self, id: &str, kind: CredentialKind, needed: bool) -> SecretSnapshot {
        if !needed {
            return SecretSnapshot::Unknown;
        }
        match self.credentials.get(id, kind) {
            Ok(value) => SecretSnapshot::Known(value),
            Err(err) => {
                log_warn(
                    "storage",
                    &format!(
                        "Could not snapshot credential {} for {id}: {err}",
                        kind.as_str()
                    ),
                );
                SecretSnapshot::Unknown
            }
        }
    }

    fn restore_secret(&self, id: &str, kind: CredentialKind, snapshot: &SecretSnapshot) {
        let Some(value) = snapshot.value() else {
            return;
        };
        if let Err(err) = self.credentials.set(id, kind, value) {
            log_warn(
                "storage",
                &format!(
                    "Could not restore credential {} for {id}: {err}",
                    kind.as_str()
                ),
            );
        }
    }
}

/// Helper for tests: write connections directly to a file without keychain.
pub fn write_config_file_for_test(
    path: &Path,
    connections: &[ConnectionConfig],
) -> std::io::Result<()> {
    let raw = serialize_connections(connections).map_err(std::io::Error::other)?;
    fs::write(path, raw)
}

#[allow(dead_code)]
fn _assert_credential_error_is_send_sync(_: CredentialError) {}
