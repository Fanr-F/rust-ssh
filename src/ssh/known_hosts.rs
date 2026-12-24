//! Trust-on-first-use host key pinning in `~/.rust-ssh/known_hosts.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::logging::log_warn;
use crate::storage::config::{read_private_file, write_private_file_atomic};

pub const LAST_SEEN_REFRESH_MS: i64 = 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownHostEntry {
    pub fingerprint: String,
    pub first_seen: String,
    pub last_seen: String,
}

pub type KnownHostsFile = BTreeMap<String, KnownHostEntry>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyVerification {
    Trusted {
        fingerprint: String,
    },
    New {
        fingerprint: String,
    },
    Mismatch {
        message: String,
        fingerprint: String,
        expected: String,
    },
    Error {
        message: String,
        fingerprint: Option<String>,
    },
}

impl HostKeyVerification {
    pub fn ok(&self) -> bool {
        matches!(self, Self::Trusted { .. } | Self::New { .. })
    }

    pub fn status(&self) -> &'static str {
        match self {
            Self::Trusted { .. } => "trusted",
            Self::New { .. } => "new",
            Self::Mismatch { .. } => "mismatch",
            Self::Error { .. } => "error",
        }
    }

    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::Trusted { fingerprint } | Self::New { fingerprint } => Some(fingerprint),
            Self::Mismatch { fingerprint, .. } => Some(fingerprint),
            Self::Error { fingerprint, .. } => fingerprint.as_deref(),
        }
    }

    pub fn expected(&self) -> Option<&str> {
        match self {
            Self::Mismatch { expected, .. } => Some(expected),
            _ => None,
        }
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Mismatch { message, .. } | Self::Error { message, .. } => Some(message),
            _ => None,
        }
    }
}

/// Key used in `known_hosts.json`; IPv6 hosts are bracketed.
pub fn known_host_key_id(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// OpenSSH-style SHA-256 fingerprint: `SHA256:` + unpadded standard base64 of
/// the SHA-256 digest over the public key blob.
pub fn fingerprint_host_key(key: &[u8]) -> String {
    let digest = Sha256::digest(key);
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

fn is_record(value: &serde_json::Value) -> bool {
    value.is_object()
}

/// Parse the TOFU store; malformed data fails closed.
pub fn parse_known_hosts(raw: &str) -> Result<KnownHostsFile, String> {
    let parsed: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| format!("Known-hosts file is not valid JSON: {e}"))?;
    if !is_record(&parsed) {
        return Err("Known-hosts file must be a JSON object".to_string());
    }
    let mut result = KnownHostsFile::new();
    for (id, value) in parsed.as_object().expect("record checked").iter() {
        let valid = value.as_object().is_some_and(|obj| {
            ["fingerprint", "firstSeen", "lastSeen"]
                .iter()
                .all(|k| obj.get(*k).and_then(|v| v.as_str()).is_some())
        });
        if !valid {
            return Err(format!("Invalid known-hosts entry for {id}"));
        }
        let obj = value.as_object().expect("validated above");
        result.insert(
            id.clone(),
            KnownHostEntry {
                fingerprint: obj["fingerprint"].as_str().unwrap_or_default().to_string(),
                first_seen: obj["firstSeen"].as_str().unwrap_or_default().to_string(),
                last_seen: obj["lastSeen"].as_str().unwrap_or_default().to_string(),
            },
        );
    }
    Ok(result)
}

fn iso_from_millis(millis: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(millis)
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp_millis(0).expect("epoch"))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn serialize_known_hosts(store: &KnownHostsFile) -> Result<String, String> {
    serde_json::to_string_pretty(store).map_err(|e| e.to_string())
}

type ReadFn = Arc<dyn Fn(&Path) -> std::io::Result<Option<String>> + Send + Sync>;
type WriteFn = Arc<dyn Fn(&Path, &str) -> std::io::Result<()> + Send + Sync>;

/// Trust-on-first-use host key store. All reads/writes are serialized by an
/// internal mutex so concurrent tabs cannot corrupt the JSON file.
pub struct KnownHostsStore {
    file_path: PathBuf,
    lock: Mutex<()>,
    read_file: ReadFn,
    write_file: WriteFn,
}

impl KnownHostsStore {
    pub fn new(file_path: impl Into<PathBuf>) -> Self {
        Self {
            file_path: file_path.into(),
            lock: Mutex::new(()),
            read_file: Arc::new(read_private_file),
            write_file: Arc::new(write_private_file_atomic),
        }
    }

    /// Test hook: inject file I/O to simulate corrupt files or failing writes.
    pub fn with_io<R, W>(file_path: impl Into<PathBuf>, read_file: R, write_file: W) -> Self
    where
        R: Fn(&Path) -> std::io::Result<Option<String>> + Send + Sync + 'static,
        W: Fn(&Path, &str) -> std::io::Result<()> + Send + Sync + 'static,
    {
        Self {
            file_path: file_path.into(),
            lock: Mutex::new(()),
            read_file: Arc::new(read_file),
            write_file: Arc::new(write_file),
        }
    }

    pub fn with_default_path() -> Self {
        Self::new(crate::storage::paths::known_hosts_path())
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    fn load(&self) -> Result<KnownHostsFile, String> {
        match (self.read_file)(&self.file_path) {
            Ok(None) => Ok(KnownHostsFile::new()),
            Ok(Some(raw)) => parse_known_hosts(&raw),
            Err(err) => Err(err.to_string()),
        }
    }

    fn write(&self, store: &KnownHostsFile) -> Result<(), String> {
        let raw = serialize_known_hosts(store)?;
        (self.write_file)(&self.file_path, &raw).map_err(|e| e.to_string())
    }

    /// Verify using the current clock.
    pub fn verify(&self, host: &str, port: u16, key: &[u8]) -> HostKeyVerification {
        self.verify_at(host, port, key, Utc::now().timestamp_millis())
    }

    /// Deterministic verification with an injected timestamp (milliseconds).
    pub fn verify_at(&self, host: &str, port: u16, key: &[u8], now_ms: i64) -> HostKeyVerification {
        let id = known_host_key_id(host, port);
        let fingerprint = fingerprint_host_key(key);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());

        let mut store = match self.load() {
            Ok(store) => store,
            Err(err) => {
                return HostKeyVerification::Error {
                    message: format!("Could not read {}: {err}", self.file_path.display()),
                    fingerprint: Some(fingerprint),
                };
            }
        };

        if let Some(existing) = store.get(&id) {
            if existing.fingerprint != fingerprint {
                let expected = existing.fingerprint.clone();
                return HostKeyVerification::Mismatch {
                    message: format!(
                        "Host key for {id} changed. Expected {expected}, got {fingerprint}. If the server was rebuilt intentionally, remove its entry from {}.",
                        self.file_path.display()
                    ),
                    fingerprint,
                    expected,
                };
            }

            // Trusted key: refresh lastSeen at most once per hour. A write
            // failure never fails the connection.
            let last_seen_ms = DateTime::parse_from_rfc3339(&existing.last_seen)
                .ok()
                .map(|dt| dt.timestamp_millis());
            let stale = match last_seen_ms {
                Some(ms) => now_ms.saturating_sub(ms) >= LAST_SEEN_REFRESH_MS,
                None => true,
            };
            if stale {
                if let Some(entry) = store.get_mut(&id) {
                    entry.last_seen = iso_from_millis(now_ms);
                }
                if let Err(reason) = self.write(&store) {
                    log_warn(
                        "known-hosts",
                        &format!("Could not update lastSeen for {id}: {reason}"),
                    );
                }
            }
            return HostKeyVerification::Trusted { fingerprint };
        }

        let now = iso_from_millis(now_ms);
        store.insert(
            id.clone(),
            KnownHostEntry {
                fingerprint: fingerprint.clone(),
                first_seen: now.clone(),
                last_seen: now,
            },
        );
        if let Err(reason) = self.write(&store) {
            return HostKeyVerification::Error {
                message: format!(
                    "Could not save the host key to {}: {reason}",
                    self.file_path.display()
                ),
                fingerprint: Some(fingerprint),
            };
        }
        log_warn(
            "known-hosts",
            &format!("Pinned new host key for {id}: {fingerprint}"),
        );
        HostKeyVerification::New { fingerprint }
    }
}
