//! OS credential storage.
//!
//! On Windows the original Bun client stores secrets in Credential Manager as:
//!   target   = `ssh-cli/<connectionId>:<password|passphrase>`
//!   username = `<connectionId>:<password|passphrase>`
//!
//! `windows-native-keyring-store` allows an explicit target modifier, so the
//! exact same Credential Manager entry is read and written by both clients.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use thiserror::Error;

pub const SERVICE: &str = "ssh-cli";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialKind {
    Password,
    Passphrase,
}

impl CredentialKind {
    pub const ALL: [CredentialKind; 2] = [CredentialKind::Password, CredentialKind::Passphrase];

    pub fn as_str(self) -> &'static str {
        match self {
            CredentialKind::Password => "password",
            CredentialKind::Passphrase => "passphrase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("OS keychain {action} failed: {reason}")]
pub struct CredentialError {
    pub action: &'static str,
    pub reason: String,
}

impl CredentialError {
    pub fn new(action: &'static str, reason: impl Into<String>) -> Self {
        Self {
            action,
            reason: reason.into(),
        }
    }
}

/// Injectable credential backend used by `ConnectionStore`.
pub trait CredentialStore: Send + Sync {
    fn get(&self, id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError>;
    /// Store a secret, or delete the entry when `value` is `None`/empty.
    fn set(
        &self,
        id: &str,
        kind: CredentialKind,
        value: Option<&str>,
    ) -> Result<(), CredentialError>;
    /// Best-effort cleanup for both kinds of a connection.
    fn delete_all(&self, id: &str) -> Result<(), CredentialError>;
}

/// Credential name used by the original implementation.
pub fn secret_name(id: &str, kind: CredentialKind) -> String {
    format!("{id}:{}", kind.as_str())
}

/// Windows Credential Manager target used by Bun.secrets.
pub fn bun_windows_target(id: &str, kind: CredentialKind) -> String {
    format!("{SERVICE}/{}", secret_name(id, kind))
}

/// In-memory credential store for tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    secrets: Mutex<HashMap<(String, CredentialKind), String>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> HashMap<(String, CredentialKind), String> {
        self.secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn insert_for_test(&self, id: &str, kind: CredentialKind, value: &str) {
        self.secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((id.to_string(), kind), value.to_string());
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get(&self, id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        Ok(self
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(id.to_string(), kind))
            .cloned())
    }

    fn set(
        &self,
        id: &str,
        kind: CredentialKind,
        value: Option<&str>,
    ) -> Result<(), CredentialError> {
        let mut secrets = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut secrets = self.secrets.lock().unwrap_or_else(|e| e.into_inner());
        secrets.remove(&(id.to_string(), CredentialKind::Password));
        secrets.remove(&(id.to_string(), CredentialKind::Passphrase));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Windows implementation: keyring-core + windows-native-keyring-store with an
// explicit target modifier that matches Bun.secrets byte for byte.
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use super::*;

    static STORE_INIT: OnceLock<Result<(), String>> = OnceLock::new();

    fn ensure_store() {
        let result = STORE_INIT.get_or_init(|| {
            let store = windows_native_keyring_store::Store::new().map_err(|e| e.to_string())?;
            keyring_core::set_default_store(store);
            Ok(())
        });
        if let Err(reason) = result {
            // Surface through the same error channel as real keychain errors.
            // (Every entry constructor below will fail with NoDefaultStore or
            // an equivalent error when initialization failed.)
            let _ = reason;
        }
    }

    fn entry_with_target(
        user: &str,
        target: &str,
    ) -> Result<keyring_core::Entry, keyring_core::Error> {
        ensure_store();
        let modifiers: HashMap<&str, &str> = HashMap::from([("target", target)]);
        keyring_core::Entry::new_with_modifiers(SERVICE, user, &modifiers)
    }

    /// Candidate targets: exact Bun target first, then common legacy variants.
    pub fn candidate_targets(id: &str, kind: CredentialKind) -> Vec<String> {
        let name = secret_name(id, kind);
        vec![
            format!("{SERVICE}/{name}"),
            format!("{name}.{SERVICE}"),
            format!("{SERVICE}.{name}"),
            name,
        ]
    }

    fn decode_secret_bytes(bytes: Vec<u8>) -> Result<String, String> {
        // Bun.secrets stores raw UTF-8 bytes in CredentialBlob. Entries
        // written by older versions of this adapter used keyring's password
        // API, which stores UTF-16LE; accept both formats when reading.
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if !text.contains('\0') {
                return Ok(text);
            }
        }
        if bytes.len().is_multiple_of(2) {
            let (pairs, _) = bytes.as_chunks::<2>();
            let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
            if let Ok(text) = String::from_utf16(&units) {
                return Ok(text);
            }
        }
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }

    pub fn get(id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        let name = secret_name(id, kind);
        for target in candidate_targets(id, kind) {
            let entry = entry_with_target(&name, &target)
                .map_err(|e| CredentialError::new("read", e.to_string()))?;
            match entry.get_secret() {
                Ok(bytes) => {
                    return decode_secret_bytes(bytes)
                        .map(Some)
                        .map_err(|e| CredentialError::new("read", e));
                }
                Err(keyring_core::Error::NoEntry) => continue,
                Err(err) => return Err(CredentialError::new("read", err.to_string())),
            }
        }
        Ok(None)
    }

    pub fn set(id: &str, kind: CredentialKind, value: Option<&str>) -> Result<(), CredentialError> {
        let name = secret_name(id, kind);
        let target = bun_windows_target(id, kind);
        match value {
            None | Some("") => delete_targets(&name, &candidate_targets(id, kind), "delete"),
            Some(v) => {
                let entry = entry_with_target(&name, &target)
                    .map_err(|e| CredentialError::new("write", e.to_string()))?;
                // Raw UTF-8 bytes match Bun.secrets' CredentialBlob format.
                entry
                    .set_secret(v.as_bytes())
                    .map_err(|e| CredentialError::new("write", e.to_string()))
            }
        }
    }

    fn delete_targets(
        user: &str,
        targets: &[String],
        action: &'static str,
    ) -> Result<(), CredentialError> {
        for target in targets {
            let entry = entry_with_target(user, target)
                .map_err(|e| CredentialError::new(action, e.to_string()))?;
            match entry.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => {}
                Err(err) => return Err(CredentialError::new(action, err.to_string())),
            }
        }
        Ok(())
    }

    pub fn delete_all(id: &str) -> Result<(), CredentialError> {
        let mut first_error: Option<CredentialError> = None;
        for kind in CredentialKind::ALL {
            let name = secret_name(id, kind);
            if let Err(err) = delete_targets(&name, &candidate_targets(id, kind), "delete") {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Non-Windows implementation using keyring's v1 API.
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
mod platform {
    use super::*;

    fn entry(id: &str, kind: CredentialKind) -> Result<keyring::Entry, keyring::Error> {
        keyring::Entry::new(SERVICE, &secret_name(id, kind))
    }

    pub fn get(id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        let entry = entry(id, kind).map_err(|e| CredentialError::new("read", e.to_string()))?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(CredentialError::new("read", err.to_string())),
        }
    }

    pub fn set(id: &str, kind: CredentialKind, value: Option<&str>) -> Result<(), CredentialError> {
        let entry = entry(id, kind).map_err(|e| {
            CredentialError::new(
                if value.is_some() { "write" } else { "delete" },
                e.to_string(),
            )
        })?;
        match value {
            Some(v) if !v.is_empty() => entry
                .set_password(v)
                .map_err(|e| CredentialError::new("write", e.to_string())),
            _ => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(CredentialError::new("delete", err.to_string())),
            },
        }
    }

    pub fn delete_all(id: &str) -> Result<(), CredentialError> {
        let mut first_error = None;
        for kind in CredentialKind::ALL {
            if let Err(err) = set(id, kind, None) {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

/// Real OS keychain store.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringCredentialStore;

impl KeyringCredentialStore {
    pub fn new() -> Self {
        Self
    }
}

impl CredentialStore for KeyringCredentialStore {
    fn get(&self, id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        platform::get(id, kind)
    }

    fn set(
        &self,
        id: &str,
        kind: CredentialKind,
        value: Option<&str>,
    ) -> Result<(), CredentialError> {
        platform::set(id, kind, value)
    }

    fn delete_all(&self, id: &str) -> Result<(), CredentialError> {
        platform::delete_all(id)
    }
}
