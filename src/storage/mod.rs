//! Persistence helpers for connections, host keys and credentials.
//!
//! All functions here are synchronous and UI-free so they can be unit tested
//! directly. The TUI calls them for small metadata operations; keychain and
//! file writes are expected to be quick.

pub mod config;
pub mod connections;
pub mod credentials;
pub mod migration;
pub mod paths;
pub mod schema;

pub use connections::{ConnectionStore, ConnectionUpdate, StoreOptions};
pub use credentials::{
    CredentialError, CredentialKind, CredentialStore, KeyringCredentialStore, MemoryCredentialStore,
};
