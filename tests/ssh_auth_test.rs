use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use rust_ssh::ssh::auth::{
    build_connect_config, discover_default_key, resolve_home_path, AgentTarget, AuthMethod,
    AuthOptions, DEFAULT_KEY_NAMES, READY_TIMEOUT,
};
use rust_ssh::types::{AuthType, ConnectionConfig};

fn connection(overrides: impl FnOnce(&mut ConnectionConfig)) -> ConnectionConfig {
    let mut c = ConnectionConfig::new("c1", "Prod", "example.com", 22, "root", AuthType::Key);
    c.created_at = "2026-01-01T00:00:00.000Z".to_string();
    overrides(&mut c);
    c
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn home_with_key(content: &str) -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let ssh_dir = home.path().join(".ssh");
    fs::create_dir_all(&ssh_dir).unwrap();
    let key_path = ssh_dir.join("id_ed25519");
    fs::write(&key_path, content).unwrap();
    (home, key_path)
}

fn empty_home() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn reads_explicit_key_file_with_passphrase() {
    let (home, key_path) = home_with_key("PRIVATE-KEY");
    let c = connection(|c| {
        c.private_key_path = Some(key_path.to_string_lossy().to_string());
        c.passphrase = Some("secret".to_string());
    });
    let plan = build_connect_config(&c, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    let AuthMethod::Key {
        bytes,
        passphrase,
        resolved_path,
        ..
    } = &plan.method
    else {
        panic!("expected key auth, got {:?}", plan.method);
    };
    assert_eq!(bytes.as_slice(), b"PRIVATE-KEY");
    assert_eq!(passphrase.as_deref(), Some("secret"));
    assert_eq!(resolved_path, &key_path);
    assert_eq!(plan.ready_timeout, READY_TIMEOUT);
}

#[test]
fn expands_tilde_using_supplied_home_directory() {
    let (home, _) = home_with_key("PRIVATE-KEY");
    let c = connection(|c| c.private_key_path = Some("~/.ssh/id_ed25519".to_string()));
    let plan = build_connect_config(&c, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    assert_eq!(plan.key_bytes().unwrap().as_slice(), b"PRIVATE-KEY");
    assert_eq!(
        resolve_home_path("~/a/b", home.path()),
        home.path().join("a").join("b")
    );
    assert_eq!(resolve_home_path("~", home.path()), home.path());
    assert_eq!(
        resolve_home_path("~\\a", home.path()),
        home.path().join("a")
    );
    assert_eq!(
        resolve_home_path("relative/key", home.path()),
        PathBuf::from("relative/key")
    );
}

#[test]
fn discovers_default_key_when_no_path_configured() {
    let (home, key_path) = home_with_key("PRIVATE-KEY");
    assert_eq!(discover_default_key(home.path()), Some(key_path.clone()));

    let c = connection(|c| c.private_key_path = None);
    let plan = build_connect_config(&c, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    assert_eq!(plan.key_bytes().unwrap().as_slice(), b"PRIVATE-KEY");

    // Empty string is treated as "not configured".
    let c_empty = connection(|c| c.private_key_path = Some(String::new()));
    let plan = build_connect_config(&c_empty, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    assert_eq!(plan.key_bytes().unwrap().as_slice(), b"PRIVATE-KEY");
}

#[test]
fn default_key_discovery_uses_documented_order() {
    assert_eq!(
        DEFAULT_KEY_NAMES,
        [
            "id_ed25519",
            "id_ecdsa",
            "id_rsa",
            "id_dsa",
            "id_ecdsa_sk",
            "id_ed25519_sk"
        ]
    );
    let home = empty_home();
    let ssh_dir = home.path().join(".ssh");
    fs::create_dir_all(&ssh_dir).unwrap();
    fs::write(ssh_dir.join("id_rsa"), "RSA").unwrap();
    fs::write(ssh_dir.join("id_ed25519"), "ED").unwrap();
    fs::write(ssh_dir.join("id_ecdsa"), "ECDSA").unwrap();

    assert_eq!(
        discover_default_key(home.path()),
        Some(ssh_dir.join("id_ed25519"))
    );
    fs::remove_file(ssh_dir.join("id_ed25519")).unwrap();
    assert_eq!(
        discover_default_key(home.path()),
        Some(ssh_dir.join("id_ecdsa"))
    );
    fs::remove_file(ssh_dir.join("id_ecdsa")).unwrap();
    assert_eq!(
        discover_default_key(home.path()),
        Some(ssh_dir.join("id_rsa"))
    );
}

#[test]
fn caches_key_bytes_by_path_and_metadata() {
    let (home, key_path) = home_with_key("PRIVATE-KEY");
    let c = connection(|c| c.private_key_path = Some(key_path.to_string_lossy().to_string()));
    let opts = AuthOptions::new(home.path(), env(&[]));
    let first = build_connect_config(&c, &opts).unwrap();
    let second = build_connect_config(&c, &opts).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        first.key_bytes().unwrap(),
        second.key_bytes().unwrap()
    ));

    // Changing the file size invalidates the cache entry.
    fs::write(&key_path, "PRIVATE-KEY-CHANGED").unwrap();
    let third = build_connect_config(&c, &opts).unwrap();
    assert_eq!(
        third.key_bytes().unwrap().as_slice(),
        b"PRIVATE-KEY-CHANGED"
    );
    assert!(!std::sync::Arc::ptr_eq(
        first.key_bytes().unwrap(),
        third.key_bytes().unwrap()
    ));
}

#[test]
fn falls_back_to_agent_when_no_key_exists() {
    let home = empty_home();
    let c = connection(|c| c.private_key_path = None);
    let plan = build_connect_config(
        &c,
        &AuthOptions::new(home.path(), env(&[("SSH_AUTH_SOCK", "/tmp/agent.sock")])),
    )
    .unwrap();
    assert_eq!(
        plan.agent(),
        Some(&AgentTarget::UnixSocket("/tmp/agent.sock".to_string()))
    );
    assert!(plan.key_bytes().is_none());

    // Windows named-pipe fallback is opt-in via AuthOptions (from_process).
    let mut opts = AuthOptions::new(home.path(), env(&[]));
    opts.windows_agent_pipe = true;
    let plan = build_connect_config(&c, &opts).unwrap();
    assert_eq!(plan.agent(), Some(&AgentTarget::WindowsPipe));
}

#[test]
fn fails_clearly_when_no_key_and_no_agent_are_available() {
    let home = empty_home();
    let c = connection(|c| c.private_key_path = None);
    let err = build_connect_config(&c, &AuthOptions::new(home.path(), env(&[]))).unwrap_err();
    assert!(err.contains("No SSH private key found"), "{err}");
}

#[test]
fn reports_unreadable_configured_key_with_path_and_reason() {
    let home = empty_home();
    let missing = home.path().join("missing");
    let c = connection(|c| c.private_key_path = Some(missing.to_string_lossy().to_string()));
    let err = build_connect_config(&c, &AuthOptions::new(home.path(), env(&[]))).unwrap_err();
    assert!(err.contains("Could not read private key"), "{err}");
    assert!(err.contains("missing"), "{err}");
}

#[test]
fn explicit_missing_key_never_falls_back_to_agent() {
    let home = empty_home();
    let c = connection(|c| {
        c.private_key_path = Some(
            home.path()
                .join("does-not-exist")
                .to_string_lossy()
                .to_string(),
        )
    });
    let err = build_connect_config(
        &c,
        &AuthOptions::new(home.path(), env(&[("SSH_AUTH_SOCK", "/tmp/agent.sock")])),
    )
    .unwrap_err();
    assert!(err.contains("Could not read private key"));
}

#[test]
fn sets_password_for_password_auth() {
    let c = connection(|c| {
        c.auth_type = AuthType::Password;
        c.password = Some("hunter2".to_string());
        c.private_key_path = None;
    });
    let plan = build_connect_config(&c, &AuthOptions::new("/nonexistent", env(&[]))).unwrap();
    assert_eq!(plan.password(), Some("hunter2"));
    assert!(plan.key_bytes().is_none());
    // Debug output must not leak the password.
    let debug = format!("{plan:?}");
    assert!(!debug.contains("hunter2"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn empty_passphrase_and_password_are_treated_as_none() {
    let (home, key_path) = home_with_key("KEY");
    let key_conn = connection(|c| {
        c.private_key_path = Some(key_path.to_string_lossy().to_string());
        c.passphrase = Some(String::new());
    });
    let plan = build_connect_config(&key_conn, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    assert_eq!(plan.passphrase(), None);

    let pw_conn = connection(|c| {
        c.auth_type = AuthType::Password;
        c.password = Some(String::new());
    });
    let plan = build_connect_config(&pw_conn, &AuthOptions::new(home.path(), env(&[]))).unwrap();
    assert_eq!(plan.password(), None);
}
