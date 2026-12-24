//! SSH error classifications and connection state.

use std::fmt;

use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SshConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Closing,
}

impl SshConnectionState {
    pub fn as_str(self) -> &'static str {
        match self {
            SshConnectionState::Disconnected => "disconnected",
            SshConnectionState::Connecting => "connecting",
            SshConnectionState::Connected => "connected",
            SshConnectionState::Closing => "closing",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshErrorKind {
    Authentication,
    Timeout,
    HostKey,
    Other,
}

impl SshErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SshErrorKind::Authentication => "authentication",
            SshErrorKind::Timeout => "timeout",
            SshErrorKind::HostKey => "host_key",
            SshErrorKind::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct SshError {
    pub kind: SshErrorKind,
    pub message: String,
}

impl SshError {
    pub fn authentication(message: impl Into<String>) -> Self {
        Self {
            kind: SshErrorKind::Authentication,
            message: message.into(),
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: SshErrorKind::Timeout,
            message: message.into(),
        }
    }

    pub fn host_key(message: impl Into<String>) -> Self {
        Self {
            kind: SshErrorKind::HostKey,
            message: message.into(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: SshErrorKind::Other,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct AuthenticationError(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct ConnectionTimeoutError(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct HostKeyError(pub String);

impl fmt::Display for SshConnectionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
