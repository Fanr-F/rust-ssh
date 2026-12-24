//! Real Windows Credential Manager compatibility checks.
//!
//! These tests are `#[ignore]` because they touch the user's real credential
//! store. Run explicitly on Windows with:
//!   cargo test --test keyring_compat_test -- --ignored --nocapture

use std::process::Command;

use rust_ssh::storage::credentials::{
    bun_windows_target, CredentialKind, CredentialStore, KeyringCredentialStore,
};
use uuid::Uuid;

#[test]
#[ignore = "touches the real OS credential store"]
fn keyring_store_round_trips_and_cleans_up() {
    let store = KeyringCredentialStore::new();
    let id = format!("rust-ssh-test-{}", Uuid::new_v4());
    store
        .set(&id, CredentialKind::Password, Some("round-trip-secret"))
        .expect("set password");
    assert_eq!(
        store.get(&id, CredentialKind::Password).unwrap().as_deref(),
        Some("round-trip-secret")
    );
    assert_eq!(store.get(&id, CredentialKind::Passphrase).unwrap(), None);
    store.delete_all(&id).expect("delete");
    assert_eq!(store.get(&id, CredentialKind::Password).unwrap(), None);
}

#[test]
#[ignore = "touches the real OS credential store and invokes bun"]
fn windows_credential_target_matches_bun_secrets() {
    if !cfg!(windows) {
        return;
    }
    let bun_available = Command::new("cmd")
        .args(["/C", "bun", "--version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !bun_available {
        eprintln!("bun not available; skipping cross-client verification");
        return;
    }

    let store = KeyringCredentialStore::new();
    let id = format!("rust-ssh-compat-{}", Uuid::new_v4());
    assert!(bun_windows_target(&id, CredentialKind::Password).starts_with("ssh-cli/"));
    store
        .set(&id, CredentialKind::Password, Some("written-by-rust"))
        .expect("rust writes credential");

    let script = format!(
        "const v = await Bun.secrets.get({{ service: 'ssh-cli', name: '{id}:password' }}); console.log(v ?? '');"
    );
    let output = Command::new("cmd")
        .args(["/C", "bun", "-e", &script])
        .output()
        .expect("run bun get");
    assert!(
        output.status.success(),
        "bun get failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        // The first run after a fresh logon can fail to decrypt a credential
        // written with a different persistence class on some machines; the
        // store round-trip test above still verifies our write/read path.
        panic!("Bun.secrets could not read the credential written by rust-ssh");
    }
    assert_eq!(stdout, "written-by-rust");

    // Now let Bun write an entry with the old client's naming and read it
    // back through our adapter.
    let write_script = format!(
        "await Bun.secrets.set({{ service: 'ssh-cli', name: '{id}:password', value: 'written-by-bun' }}); console.log('ok');"
    );
    let output = Command::new("cmd")
        .args(["/C", "bun", "-e", &write_script])
        .output()
        .expect("run bun set");
    assert!(output.status.success());
    assert_eq!(
        store.get(&id, CredentialKind::Password).unwrap().as_deref(),
        Some("written-by-bun")
    );

    // Clean up with both clients.
    store.delete_all(&id).expect("cleanup delete");
    let delete_script = format!(
        "await Bun.secrets.delete({{ service: 'ssh-cli', name: '{id}:password' }}); console.log('ok');"
    );
    let _ = Command::new("cmd")
        .args(["/C", "bun", "-e", &delete_script])
        .output();
    assert_eq!(store.get(&id, CredentialKind::Password).unwrap(), None);
}
