use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rust_ssh::storage::connections::{ConnectionStore, ConnectionUpdate, StoreOptions};
use rust_ssh::storage::credentials::{
    CredentialError, CredentialKind, CredentialStore, MemoryCredentialStore,
};
use rust_ssh::types::{AuthType, ConnectionConfig};

struct TestCredentials {
    secrets: Mutex<HashMap<(String, CredentialKind), String>>,
    fail_get: AtomicBool,
    fail_set: AtomicBool,
    fail_delete: AtomicBool,
}

impl TestCredentials {
    fn new() -> Self {
        Self {
            secrets: Mutex::new(HashMap::new()),
            fail_get: AtomicBool::new(false),
            fail_set: AtomicBool::new(false),
            fail_delete: AtomicBool::new(false),
        }
    }

    fn put(&self, id: &str, kind: CredentialKind, value: &str) {
        self.secrets
            .lock()
            .unwrap()
            .insert((id.to_string(), kind), value.to_string());
    }

    fn get_raw(&self, id: &str, kind: CredentialKind) -> Option<String> {
        self.secrets
            .lock()
            .unwrap()
            .get(&(id.to_string(), kind))
            .cloned()
    }

    fn has(&self, id: &str, kind: CredentialKind) -> bool {
        self.secrets
            .lock()
            .unwrap()
            .contains_key(&(id.to_string(), kind))
    }
}

impl CredentialStore for TestCredentials {
    fn get(&self, id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        if self.fail_get.load(Ordering::SeqCst) {
            return Err(CredentialError::new("read", "mock read failure"));
        }
        Ok(self.get_raw(id, kind))
    }

    fn set(
        &self,
        id: &str,
        kind: CredentialKind,
        value: Option<&str>,
    ) -> Result<(), CredentialError> {
        if self.fail_set.load(Ordering::SeqCst) {
            return Err(CredentialError::new("write", "mock write failure"));
        }
        let mut secrets = self.secrets.lock().unwrap();
        match value {
            Some(v) if !v.is_empty() => {
                secrets.insert((id.to_string(), kind), v.to_string());
            }
            _ => {
                secrets.remove(&(id.to_string(), kind));
            }
        }
        Ok(())
    }

    fn delete_all(&self, id: &str) -> Result<(), CredentialError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(CredentialError::new("delete", "mock delete failure"));
        }
        let mut secrets = self.secrets.lock().unwrap();
        secrets.remove(&(id.to_string(), CredentialKind::Password));
        secrets.remove(&(id.to_string(), CredentialKind::Passphrase));
        Ok(())
    }
}

fn connection(overrides: impl FnOnce(&mut ConnectionConfig)) -> ConnectionConfig {
    let mut c = ConnectionConfig::new("c1", "Prod", "example.com", 22, "root", AuthType::Password);
    c.created_at = "2026-01-01T00:00:00.000Z".to_string();
    overrides(&mut c);
    c
}

struct Setup {
    _dir: tempfile::TempDir,
    store: ConnectionStore,
    credentials: Arc<TestCredentials>,
    config_path: PathBuf,
    fail_writes: Arc<AtomicBool>,
    writes: Arc<Mutex<usize>>,
}

fn setup(raw: Option<Vec<ConnectionConfig>>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    if let Some(connections) = raw {
        let raw_text = rust_ssh::storage::schema::serialize_connections(&connections).unwrap();
        // Serialization strips secrets, so tests that need legacy plaintext
        // write the JSON manually via helper below when needed.
        fs::write(&config_path, raw_text).unwrap();
    }
    setup_with_file(dir, config_path)
}

fn setup_with_raw(raw: &str) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    fs::write(&config_path, raw).unwrap();
    setup_with_file(dir, config_path)
}

fn setup_with_file(dir: tempfile::TempDir, config_path: PathBuf) -> Setup {
    let credentials = Arc::new(TestCredentials::new());
    let fail_writes = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(Mutex::new(0usize));
    let fw = fail_writes.clone();
    let w = writes.clone();
    let store = ConnectionStore::new(
        StoreOptions::at(&config_path)
            .with_credentials(credentials.clone())
            .with_write_file(move |path: &Path, contents: &str| {
                *w.lock().unwrap() += 1;
                if fw.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("disk full"));
                }
                fs::write(path, contents)
            }),
    );
    Setup {
        _dir: dir,
        store,
        credentials,
        config_path,
        fail_writes,
        writes,
    }
}

fn legacy_json(entries: &[serde_json::Value]) -> String {
    serde_json::to_string_pretty(entries).unwrap()
}

#[test]
fn update_restores_previous_credential_when_config_write_fails() {
    let s = setup(Some(vec![connection(|_| {})]));
    s.store.get_all().unwrap();
    s.credentials
        .put("c1", CredentialKind::Password, "old-secret");

    s.fail_writes.store(true, Ordering::SeqCst);
    let err = s
        .store
        .update(
            "c1",
            ConnectionUpdate::with_password(Some("new-secret".to_string())),
        )
        .unwrap_err();
    assert!(err.contains("disk full"), "{err}");
    assert_eq!(
        s.credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("old-secret")
    );
}

#[test]
fn update_removes_new_credential_when_config_write_fails() {
    let s = setup(Some(vec![connection(|c| c.auth_type = AuthType::Key)]));
    s.store.get_all().unwrap();
    s.fail_writes.store(true, Ordering::SeqCst);
    let mut update = ConnectionUpdate::with_password(Some("new-secret".to_string()));
    update.auth_type = Some(AuthType::Password);
    let err = s.store.update("c1", update).unwrap_err();
    assert!(err.contains("disk full"));
    assert!(!s.credentials.has("c1", CredentialKind::Password));
}

#[test]
fn update_writes_new_credential_and_clears_stale_auth_type_on_success() {
    let s = setup(Some(vec![connection(|_| {})]));
    s.store.get_all().unwrap();
    s.credentials
        .put("c1", CredentialKind::Password, "old-secret");

    s.store
        .update("c1", ConnectionUpdate::with_auth_type(AuthType::Key))
        .unwrap();

    assert!(!s.credentials.has("c1", CredentialKind::Password));
    let on_disk = fs::read_to_string(&s.config_path).unwrap();
    assert!(!on_disk.contains("old-secret"));
    let parsed: serde_json::Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(parsed[0]["authType"], "key");
}

#[test]
fn add_stores_secret_and_strips_it_from_disk() {
    let s = setup(None);
    let mut new_conn = connection(|c| {
        c.id = "c2".to_string();
        c.name = "Staging".to_string();
        c.host = "staging.example.com".to_string();
        c.password = Some("new-secret".to_string());
    });
    new_conn.id = "c2".to_string();
    s.store.add(new_conn).unwrap();

    assert_eq!(
        s.credentials
            .get_raw("c2", CredentialKind::Password)
            .as_deref(),
        Some("new-secret")
    );
    let raw = fs::read_to_string(&s.config_path).unwrap();
    assert!(!raw.contains("new-secret"));
    assert!(!raw.contains("\"password\":"));
    let loaded = s.store.get_all().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].password, None);
}

#[test]
fn add_generates_missing_id_and_created_at() {
    let s = setup(None);
    let mut c = connection(|c| {
        c.id.clear();
        c.created_at.clear();
    });
    c.id.clear();
    s.store.add(c).unwrap();
    let loaded = s.store.get_all().unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(!loaded[0].id.is_empty());
    assert!(
        loaded[0].id.len() >= 32,
        "expected UUID, got {}",
        loaded[0].id
    );
    assert_ne!(loaded[0].created_at, "1970-01-01T00:00:00.000Z");
    assert!(loaded[0].created_at.ends_with('Z'));
}

#[test]
fn add_rolls_back_credentials_when_config_write_fails() {
    let s = setup(None);
    s.fail_writes.store(true, Ordering::SeqCst);
    let c = connection(|c| {
        c.id = "c9".to_string();
        c.password = Some("secret".to_string());
    });
    let err = s.store.add(c).unwrap_err();
    assert!(err.contains("disk full"));
    assert!(!s.credentials.has("c9", CredentialKind::Password));
}

#[test]
fn legacy_migration_moves_plaintext_credentials_into_keychain_and_out_of_file() {
    let raw = legacy_json(&[serde_json::json!({
        "id": "c1",
        "name": "Prod",
        "host": "example.com",
        "port": 22,
        "username": "root",
        "authType": "password",
        "password": "legacy-secret",
        "createdAt": "2026-01-01T00:00:00.000Z"
    })]);
    let s = setup_with_raw(&raw);
    let loaded = s.store.get_all().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].password, None);
    assert_eq!(
        s.credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("legacy-secret")
    );
    let on_disk = fs::read_to_string(&s.config_path).unwrap();
    assert!(!on_disk.contains("legacy-secret"));
    assert!(!on_disk.contains("\"password\":"));

    // Subsequent loads do not re-run migration.
    let writes_before = *s.writes.lock().unwrap();
    s.store.get_all().unwrap();
    assert_eq!(*s.writes.lock().unwrap(), writes_before);
}

#[test]
fn legacy_migration_failure_leaves_file_unchanged_for_retry() {
    let raw = legacy_json(&[serde_json::json!({
        "id": "c1",
        "name": "Prod",
        "host": "example.com",
        "port": 22,
        "username": "root",
        "authType": "password",
        "password": "legacy-secret",
        "createdAt": "2026-01-01T00:00:00.000Z"
    })]);
    let s = setup_with_raw(&raw);
    s.credentials.fail_set.store(true, Ordering::SeqCst);

    let loaded = s.store.get_all().unwrap();
    // In-memory copy still has the legacy secret; file is untouched.
    assert_eq!(loaded[0].password.as_deref(), Some("legacy-secret"));
    assert_eq!(fs::read_to_string(&s.config_path).unwrap(), raw);
    assert!(!s.credentials.has("c1", CredentialKind::Password));

    // Next launch retries once the keychain is available again.
    s.credentials.fail_set.store(false, Ordering::SeqCst);
    let retry = setup_with_raw(&raw);
    let loaded = retry.store.get_all().unwrap();
    assert_eq!(loaded[0].password, None);
    assert_eq!(
        retry
            .credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("legacy-secret")
    );
}

#[test]
fn migrated_entries_survive_adding_a_new_connection() {
    let raw = legacy_json(&[serde_json::json!({
        "id": "c1",
        "name": "Prod",
        "host": "example.com",
        "port": 22,
        "username": "root",
        "authType": "password",
        "password": "legacy-secret",
        "createdAt": "2026-01-01T00:00:00.000Z"
    })]);
    let s = setup_with_raw(&raw);
    s.store.get_all().unwrap();
    let new_conn = connection(|c| {
        c.id = "c2".to_string();
        c.name = "Staging".to_string();
        c.host = "staging.example.com".to_string();
        c.password = Some("new-secret".to_string());
    });
    s.store.add(new_conn).unwrap();

    let all = s.store.get_all().unwrap();
    let mut ids: Vec<String> = all.into_iter().map(|c| c.id).collect();
    ids.sort();
    assert_eq!(ids, vec!["c1", "c2"]);
    assert_eq!(
        s.credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("legacy-secret")
    );
    assert_eq!(
        s.credentials
            .get_raw("c2", CredentialKind::Password)
            .as_deref(),
        Some("new-secret")
    );
}

#[test]
fn corrupt_config_fails_closed_and_is_never_overwritten() {
    let s = setup_with_raw("{not valid json");
    let err = s.store.get_all().unwrap_err();
    assert!(err.contains("Could not load"), "{err}");
    assert!(err.contains("not valid JSON"), "{err}");
    assert_eq!(
        fs::read_to_string(&s.config_path).unwrap(),
        "{not valid json"
    );
    assert_eq!(*s.writes.lock().unwrap(), 0);

    // Adding also fails instead of clobbering the corrupt file.
    let err = s.store.add(connection(|_| {})).unwrap_err();
    assert!(err.contains("Could not load"));
    assert_eq!(
        fs::read_to_string(&s.config_path).unwrap(),
        "{not valid json"
    );
    assert_eq!(*s.writes.lock().unwrap(), 0);
}

#[test]
fn remove_deletes_config_and_credentials() {
    let s = setup(Some(vec![connection(|_| {})]));
    s.store.get_all().unwrap();
    s.credentials.put("c1", CredentialKind::Password, "pw");
    s.store.remove("c1").unwrap();
    assert!(s.store.get_all().unwrap().is_empty());
    assert!(!s.credentials.has("c1", CredentialKind::Password));
    assert!(s
        .store
        .remove("missing")
        .unwrap_err()
        .contains("Connection not found"));
}

#[test]
fn remove_ignores_credential_delete_failure_after_commit() {
    let s = setup(Some(vec![connection(|_| {})]));
    s.store.get_all().unwrap();
    s.credentials.put("c1", CredentialKind::Password, "pw");
    s.credentials.fail_delete.store(true, Ordering::SeqCst);
    s.store.remove("c1").unwrap();
    assert!(s.store.get_all().unwrap().is_empty());
    assert_eq!(
        s.credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("pw")
    );
}

#[test]
fn with_credentials_reports_missing_password_and_keychain_errors() {
    let s = setup(Some(vec![connection(|_| {})]));
    let conn = s.store.get_all().unwrap().remove(0);

    let err = s.store.with_credentials(&conn, true).unwrap_err();
    assert!(err.contains("No password is stored for \"Prod\""), "{err}");

    // require_password=false leaves it missing instead of failing.
    let loaded = s.store.with_credentials(&conn, false).unwrap();
    assert_eq!(loaded.password, None);

    s.credentials.fail_get.store(true, Ordering::SeqCst);
    let err = s.store.with_credentials(&conn, true).unwrap_err();
    assert!(
        err.contains("Could not read the password from the OS keychain:"),
        "{err}"
    );
    assert!(err.contains("mock read failure"), "{err}");
}

#[test]
fn with_credentials_loads_stored_password_and_optional_passphrase() {
    let s = setup(None);
    let mut conn = connection(|c| {
        c.id = "c1".to_string();
    });
    conn.id = "c1".to_string();
    s.credentials.put("c1", CredentialKind::Password, "pw");
    let loaded = s.store.with_credentials(&conn, true).unwrap();
    assert_eq!(loaded.password.as_deref(), Some("pw"));

    let key_conn = connection(|c| {
        c.id = "c2".to_string();
        c.auth_type = AuthType::Key;
    });
    s.credentials
        .put("c2", CredentialKind::Passphrase, "phrase");
    let loaded = s.store.with_credentials(&key_conn, true).unwrap();
    assert_eq!(loaded.passphrase.as_deref(), Some("phrase"));

    // A passphrase read failure is tolerated for key auth.
    s.credentials.fail_get.store(true, Ordering::SeqCst);
    let loaded = s.store.with_credentials(&key_conn, true).unwrap();
    assert_eq!(loaded.passphrase, None);
}

#[test]
fn last_connected_at_update_does_not_touch_stored_password() {
    let s = setup(Some(vec![connection(|_| {})]));
    s.store.get_all().unwrap();
    s.credentials.put("c1", CredentialKind::Password, "pw");
    s.store
        .update(
            "c1",
            ConnectionUpdate::with_last_connected_at("2027-01-02T03:04:05.000Z"),
        )
        .unwrap();
    let loaded = s.store.get_by_id("c1").unwrap().unwrap();
    assert_eq!(
        loaded.last_connected_at.as_deref(),
        Some("2027-01-02T03:04:05.000Z")
    );
    assert_eq!(
        s.credentials
            .get_raw("c1", CredentialKind::Password)
            .as_deref(),
        Some("pw")
    );
}

#[test]
fn update_missing_id_errors() {
    let s = setup(None);
    let err = s
        .store
        .update("nope", ConnectionUpdate::default())
        .unwrap_err();
    assert!(err.contains("Connection not found: nope"));
}

#[test]
fn memory_credential_store_round_trips() {
    let store = MemoryCredentialStore::new();
    store
        .set("id", CredentialKind::Password, Some("v"))
        .unwrap();
    assert_eq!(
        store
            .get("id", CredentialKind::Password)
            .unwrap()
            .as_deref(),
        Some("v")
    );
    store.set("id", CredentialKind::Password, None).unwrap();
    assert_eq!(store.get("id", CredentialKind::Password).unwrap(), None);
    store
        .set("id", CredentialKind::Passphrase, Some("p"))
        .unwrap();
    store.delete_all("id").unwrap();
    assert_eq!(store.get("id", CredentialKind::Passphrase).unwrap(), None);
}
