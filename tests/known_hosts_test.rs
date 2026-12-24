use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rust_ssh::ssh::known_hosts::{
    fingerprint_host_key, known_host_key_id, parse_known_hosts, HostKeyVerification,
    KnownHostsStore, LAST_SEEN_REFRESH_MS,
};

fn temp_store() -> (tempfile::TempDir, KnownHostsStore, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("known_hosts.json");
    (dir, KnownHostsStore::new(&file), file)
}

#[test]
fn formats_ipv4_and_ipv6_host_ids() {
    assert_eq!(known_host_key_id("example.com", 22), "example.com:22");
    assert_eq!(known_host_key_id("::1", 2222), "[::1]:2222");
    assert_eq!(known_host_key_id("2001:db8::1", 22), "[2001:db8::1]:22");
}

#[test]
fn produces_stable_openssh_style_fingerprints_without_padding() {
    let fp = fingerprint_host_key(b"host-key");
    assert!(fp.starts_with("SHA256:"));
    let body = fp.strip_prefix("SHA256:").unwrap();
    assert!(!body.contains('='));
    assert!(body
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/'));
    assert_eq!(fp, fingerprint_host_key(b"host-key"));
    assert_ne!(fp, fingerprint_host_key(b"host-key-2"));

    // Known test vector: SHA-256("abc") = ba7816bf... base64 unpadded.
    assert_eq!(
        fingerprint_host_key(b"abc"),
        "SHA256:ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0"
    );
}

#[test]
fn rejects_malformed_host_files() {
    assert!(parse_known_hosts("[]").unwrap_err().contains("JSON object"));
    assert!(parse_known_hosts("{\"host:22\":{\"fingerprint\":\"x\"}}")
        .unwrap_err()
        .contains("Invalid"));
    assert!(parse_known_hosts("{oops")
        .unwrap_err()
        .contains("not valid JSON"));
    assert!(parse_known_hosts(
        "{\"host:22\":{\"fingerprint\":1,\"firstSeen\":\"a\",\"lastSeen\":\"b\"}}"
    )
    .unwrap_err()
    .contains("Invalid"));
    assert!(parse_known_hosts("{}").unwrap().is_empty());
}

#[test]
fn pins_new_key_trusts_same_key_and_rejects_changed_key() {
    let (_dir, store, _file) = temp_store();
    let key_a = b"key-a";
    let key_b = b"key-b";

    let first = store.verify("example.com", 22, key_a);
    assert!(first.ok());
    assert_eq!(first.status(), "new");
    assert_eq!(
        first.fingerprint(),
        Some(fingerprint_host_key(key_a).as_str())
    );

    let second = store.verify("example.com", 22, key_a);
    assert!(second.ok());
    assert_eq!(second.status(), "trusted");

    let changed = store.verify("example.com", 22, key_b);
    assert!(!changed.ok());
    assert_eq!(changed.status(), "mismatch");
    assert_eq!(
        changed.expected(),
        Some(fingerprint_host_key(key_a).as_str())
    );
    assert_eq!(
        changed.fingerprint(),
        Some(fingerprint_host_key(key_b).as_str())
    );
    let message = changed.message().unwrap();
    assert!(message.contains("example.com:22"));
    assert!(message.contains(&fingerprint_host_key(key_a)));
    assert!(message.contains(&fingerprint_host_key(key_b)));
}

#[test]
fn pins_ipv6_hosts_under_bracketed_keys() {
    let (_dir, store, file) = temp_store();
    assert!(store.verify("::1", 2222, b"key").ok());
    let raw = fs::read_to_string(&file).unwrap();
    let parsed = parse_known_hosts(&raw).unwrap();
    assert!(parsed.contains_key("[::1]:2222"));
}

#[test]
fn fails_closed_when_the_store_is_corrupt() {
    let (_dir, store, file) = temp_store();
    fs::write(&file, "{broken").unwrap();
    let result = store.verify("example.com", 22, b"key");
    assert!(!result.ok());
    assert_eq!(result.status(), "error");
    assert!(result.message().unwrap().contains("Could not read"));
    assert!(result.message().unwrap().contains("known_hosts.json"));
    // Corrupt file must not be overwritten.
    assert_eq!(fs::read_to_string(&file).unwrap(), "{broken");
}

#[test]
fn fails_closed_when_a_new_host_key_cannot_be_saved() {
    let store = KnownHostsStore::with_io(
        "virtual-known_hosts.json",
        |_| Ok(None),
        |_, _| Err(std::io::Error::other("disk full")),
    );
    let result = store.verify("example.com", 22, b"key");
    assert!(!result.ok());
    assert_eq!(result.status(), "error");
    assert!(result
        .message()
        .unwrap()
        .contains("Could not save the host key"));
    assert!(result.message().unwrap().contains("disk full"));
}

#[test]
fn refreshes_stale_last_seen_but_throttles_immediate_checks() {
    let (_dir, store, file) = temp_store();
    let key = b"key-a";
    let id = known_host_key_id("example.com", 22);
    let t0 = 1_800_000_000_000i64;

    let first = store.verify_at("example.com", 22, key, t0);
    assert_eq!(first.status(), "new");
    let initial: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(initial[&id]["lastSeen"], initial[&id]["firstSeen"]);

    // Pretend the entry was last seen long ago.
    let mut stale = initial.clone();
    stale[&id]["lastSeen"] = serde_json::json!("2020-01-01T00:00:00.000Z");
    fs::write(&file, serde_json::to_string(&stale).unwrap()).unwrap();

    let refreshed_at = t0 + LAST_SEEN_REFRESH_MS + 1000;
    let second = store.verify_at("example.com", 22, key, refreshed_at);
    assert_eq!(second.status(), "trusted");
    let refreshed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_ne!(refreshed[&id]["lastSeen"], "2020-01-01T00:00:00.000Z");
    assert_eq!(refreshed[&id]["firstSeen"], initial[&id]["firstSeen"]);

    // A second immediate check is throttled: no further rewrite occurs.
    let third = store.verify_at("example.com", 22, key, refreshed_at + 1000);
    assert_eq!(third.status(), "trusted");
    let throttled: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(throttled[&id]["lastSeen"], refreshed[&id]["lastSeen"]);
}

#[test]
fn last_seen_refresh_write_failure_does_not_reject_a_trusted_host() {
    let initial = r#"{
      "example.com:22": {
        "fingerprint": "SHA256:old",
        "firstSeen": "2020-01-01T00:00:00.000Z",
        "lastSeen": "2020-01-01T00:00:00.000Z"
      }
    }"#;
    let fingerprint = fingerprint_host_key(b"key");
    let initial = initial.replace("SHA256:old", &fingerprint);
    let store = KnownHostsStore::with_io(
        "virtual-known_hosts.json",
        move |_| Ok(Some(initial.clone())),
        |_, _| Err(std::io::Error::other("read-only")),
    );
    let result = store.verify_at("example.com", 22, b"key", 1_800_000_000_000);
    assert!(result.ok());
    assert_eq!(result.status(), "trusted");
}

#[test]
fn invalid_last_seen_timestamp_is_refreshed() {
    let fingerprint = fingerprint_host_key(b"key");
    let initial = format!(
        r#"{{"example.com:22":{{"fingerprint":"{fingerprint}","firstSeen":"2020-01-01T00:00:00.000Z","lastSeen":"not-a-date"}}}}"#
    );
    let written = Arc::new(std::sync::Mutex::new(String::new()));
    let written_clone = written.clone();
    let store = KnownHostsStore::with_io(
        "virtual",
        move |_| Ok(Some(initial.clone())),
        move |_, contents| {
            *written_clone.lock().unwrap() = contents.to_string();
            Ok(())
        },
    );
    let result = store.verify_at("example.com", 22, b"key", 1_800_000_000_000);
    assert!(result.ok());
    assert!(written.lock().unwrap().contains("2027"));
}

#[test]
fn concurrent_verifications_are_serialized_and_all_pin_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("known_hosts.json");
    let store = Arc::new(KnownHostsStore::new(&file));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        handles.push(std::thread::spawn(move || {
            store
                .verify("example.com", 22, b"shared-key")
                .status()
                .to_string()
        }));
    }
    let mut statuses: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    statuses.sort();
    assert_eq!(statuses.iter().filter(|s| s.as_str() == "new").count(), 1);
    assert_eq!(
        statuses.iter().filter(|s| s.as_str() == "trusted").count(),
        7
    );
}

#[test]
fn read_error_is_reported_as_error_status() {
    let flag = Arc::new(AtomicBool::new(true));
    let flag_clone = flag.clone();
    let store = KnownHostsStore::with_io(
        "virtual",
        move |_| {
            if flag_clone.load(Ordering::SeqCst) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "denied",
                ))
            } else {
                Ok(None)
            }
        },
        |_, _| Ok(()),
    );
    let result = store.verify("example.com", 22, b"key");
    assert!(matches!(result, HostKeyVerification::Error { .. }));
    assert!(result.message().unwrap().contains("denied"));
}
