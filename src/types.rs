use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

/// Authentication method used by a saved connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthType {
    Key,
    Password,
}

impl AuthType {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthType::Key => "key",
            AuthType::Password => "password",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "key" => Some(AuthType::Key),
            "password" => Some(AuthType::Password),
            _ => None,
        }
    }
}

impl fmt::Display for AuthType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One saved SSH connection.
///
/// `password` and `passphrase` only ever live in memory (or the OS keychain).
/// The custom `Serialize` implementation intentionally omits them so that no
/// code path can accidentally persist a secret, and `Debug` redacts them.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: AuthType,
    pub private_key_path: Option<String>,
    pub passphrase: Option<String>,
    pub password: Option<String>,
    pub created_at: String,
    pub last_connected_at: Option<String>,
}

impl ConnectionConfig {
    /// Create a config with sensible defaults for the optional fields.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        auth_type: AuthType,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            host: host.into(),
            port,
            username: username.into(),
            auth_type,
            private_key_path: None,
            passphrase: None,
            password: None,
            created_at: DEFAULT_CREATED_AT.to_string(),
            last_connected_at: None,
        }
    }
}

pub const DEFAULT_CREATED_AT: &str = "1970-01-01T00:00:00.000Z";

impl fmt::Debug for ConnectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("auth_type", &self.auth_type)
            .field("private_key_path", &self.private_key_path)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("created_at", &self.created_at)
            .field("last_connected_at", &self.last_connected_at)
            .finish()
    }
}

impl Serialize for ConnectionConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Secrets are deliberately never serialized.
        let mut len = 7;
        if self.private_key_path.is_some() {
            len += 1;
        }
        if self.last_connected_at.is_some() {
            len += 1;
        }
        let mut state = serializer.serialize_struct("ConnectionConfig", len)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("host", &self.host)?;
        state.serialize_field("port", &self.port)?;
        state.serialize_field("username", &self.username)?;
        state.serialize_field("authType", &self.auth_type.as_str())?;
        if let Some(path) = &self.private_key_path {
            state.serialize_field("privateKeyPath", path)?;
        }
        state.serialize_field("createdAt", &self.created_at)?;
        if let Some(last) = &self.last_connected_at {
            state.serialize_field("lastConnectedAt", last)?;
        }
        state.end()
    }
}

/// ISO-8601 UTC timestamp with millisecond precision and a `Z` suffix.
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Current unix time in milliseconds.
pub fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// High-level status message category used by the status bar and SFTP panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Success,
    Warning,
    Error,
}

impl StatusKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StatusKind::Info => "info",
            StatusKind::Success => "success",
            StatusKind::Warning => "warning",
            StatusKind::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusMessage {
    pub text: String,
    pub kind: StatusKind,
}

impl StatusMessage {
    pub fn new(text: impl Into<String>, kind: StatusKind) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self::new(text, StatusKind::Info)
    }

    pub fn success(text: impl Into<String>) -> Self {
        Self::new(text, StatusKind::Success)
    }

    pub fn warning(text: impl Into<String>) -> Self {
        Self::new(text, StatusKind::Warning)
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::new(text, StatusKind::Error)
    }
}
