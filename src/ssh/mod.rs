//! SSH protocol helpers: connection state, auth planning, TOFU host keys,
//! alternate screen tracking and the russh session task.

pub mod alt_screen;
pub mod auth;
pub mod connection;
pub mod known_hosts;
pub mod types;

pub use alt_screen::AltScreenTracker;
pub use types::{
    AuthenticationError, ConnectionTimeoutError, HostKeyError, SshConnectionState, SshError,
    SshErrorKind,
};
