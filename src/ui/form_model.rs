//! Pure form state, validation and config building shared by the connection
//! form UI and the unit tests.

use crate::types::{now_iso, AuthType, ConnectionConfig};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormState {
    pub name: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub auth_type: AuthType,
    pub private_key_path: String,
    pub passphrase: String,
    pub password: String,
}

pub fn create_form_state(existing: Option<&ConnectionConfig>) -> FormState {
    match existing {
        Some(c) => FormState {
            name: c.name.clone(),
            host: c.host.clone(),
            port: c.port.to_string(),
            username: c.username.clone(),
            auth_type: c.auth_type,
            private_key_path: c
                .private_key_path
                .clone()
                .unwrap_or_else(|| "~/.ssh/id_ed25519".to_string()),
            passphrase: c.passphrase.clone().unwrap_or_default(),
            password: c.password.clone().unwrap_or_default(),
        },
        None => FormState {
            name: String::new(),
            host: String::new(),
            port: "22".to_string(),
            username: String::new(),
            auth_type: AuthType::Key,
            private_key_path: "~/.ssh/id_ed25519".to_string(),
            passphrase: String::new(),
            password: String::new(),
        },
    }
}

/// Parse a port field strictly: digits only (after trimming), integer 1-65535.
pub fn parse_port_input(value: &str) -> Option<u16> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u32 = trimmed.parse().ok()?;
    if (1..=65535).contains(&port) {
        Some(port as u16)
    } else {
        None
    }
}

/// Human-readable validation errors; empty means valid.
pub fn validate_form(state: &FormState) -> Vec<String> {
    let mut errors = Vec::new();
    if state.name.trim().is_empty() {
        errors.push("Name is required".to_string());
    }
    if state.host.trim().is_empty() {
        errors.push("Host is required".to_string());
    }
    if parse_port_input(&state.port).is_none() {
        errors.push("Port must be a number between 1 and 65535".to_string());
    }
    if state.username.trim().is_empty() {
        errors.push("Username is required".to_string());
    }
    if state.auth_type == AuthType::Password && state.password.is_empty() {
        errors.push("Password is required when auth type is Password".to_string());
    }
    errors
}

/// Build a `ConnectionConfig`, or `None` when the form is invalid.
pub fn build_connection_config(
    state: &FormState,
    existing: Option<&ConnectionConfig>,
) -> Option<ConnectionConfig> {
    if !validate_form(state).is_empty() {
        return None;
    }
    let port = parse_port_input(&state.port)?;
    let is_key = state.auth_type == AuthType::Key;
    Some(ConnectionConfig {
        id: existing
            .map(|c| c.id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        name: state.name.trim().to_string(),
        host: state.host.trim().to_string(),
        port,
        username: state.username.trim().to_string(),
        auth_type: state.auth_type,
        private_key_path: if is_key {
            Some(if state.private_key_path.is_empty() {
                "~/.ssh/id_ed25519".to_string()
            } else {
                state.private_key_path.clone()
            })
        } else {
            None
        },
        passphrase: if is_key {
            Some(state.passphrase.clone()).filter(|s| !s.is_empty())
        } else {
            None
        },
        password: if is_key {
            None
        } else {
            Some(state.password.clone())
        },
        created_at: existing
            .map(|c| c.created_at.clone())
            .unwrap_or_else(now_iso),
        last_connected_at: existing.and_then(|c| c.last_connected_at.clone()),
    })
}

/// Reference-compatible mask used by model tests: one `?` per character.
pub fn mask_password(password: &str) -> String {
    if password.is_empty() {
        " ".to_string()
    } else {
        "?".repeat(password.chars().count())
    }
}

/// Display mask used by the form renderer (one bullet per character).
pub fn mask_password_display(password: &str) -> String {
    if password.is_empty() {
        " ".to_string()
    } else {
        "•".repeat(password.chars().count())
    }
}

/// Replace a form state's active secrets with values hydrated from the
/// keychain when the keychain had the value; never overwrites typed input.
pub fn hydrate_form_secrets(state: &mut FormState, hydrated: &ConnectionConfig) {
    if state.password.is_empty() {
        if let Some(password) = &hydrated.password {
            state.password = password.clone();
        }
    }
    if state.passphrase.is_empty() {
        if let Some(passphrase) = &hydrated.passphrase {
            state.passphrase = passphrase.clone();
        }
    }
}
