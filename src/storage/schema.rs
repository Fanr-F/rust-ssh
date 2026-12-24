//! Strict validation and secret-free serialization of `config.json`.

use std::collections::HashSet;

use serde_json::Value;
use thiserror::Error;

use crate::types::{AuthType, ConnectionConfig, DEFAULT_CREATED_AT};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SchemaError {
    #[error("Connection config is not valid JSON: {0}")]
    InvalidJson(String),
    #[error("Connection config must be a JSON array")]
    NotArray,
    #[error("{0}")]
    Invalid(String),
}

fn is_record(value: &Value) -> bool {
    value.is_object()
}

fn required_string(
    record: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<String, SchemaError> {
    match record.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(SchemaError::Invalid(format!(
            "Invalid connection at index {index}: \"{key}\" must be a non-empty string"
        ))),
    }
}

fn optional_string(
    record: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<Option<String>, SchemaError> {
    match record.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(SchemaError::Invalid(format!(
            "Invalid connection at index {index}: \"{key}\" must be a string"
        ))),
    }
}

fn optional_secret(
    record: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<Option<String>, SchemaError> {
    Ok(optional_string(record, key, index)?.filter(|s| !s.is_empty()))
}

fn parse_port(value: Option<&Value>, index: usize) -> Result<u16, SchemaError> {
    let err = || {
        SchemaError::Invalid(format!(
            "Invalid connection at index {index}: \"port\" must be an integer between 1 and 65535"
        ))
    };
    match value {
        Some(Value::Number(n)) => {
            if let Some(port) = n.as_u64() {
                if (1..=65535).contains(&port) {
                    return Ok(port as u16);
                }
            }
            Err(err())
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(err());
            }
            match trimmed.parse::<u64>() {
                Ok(port) if (1..=65535).contains(&port) => Ok(port as u16),
                _ => Err(err()),
            }
        }
        _ => Err(err()),
    }
}

fn parse_connection(value: &Value, index: usize) -> Result<ConnectionConfig, SchemaError> {
    if !is_record(value) {
        return Err(SchemaError::Invalid(format!(
            "Invalid connection at index {index}: expected an object"
        )));
    }
    let record = value.as_object().expect("record checked above");
    let port = parse_port(record.get("port"), index)?;
    let auth_type = match record.get("authType") {
        Some(Value::String(s)) => AuthType::parse(s).ok_or_else(|| {
            SchemaError::Invalid(format!(
                "Invalid connection at index {index}: \"authType\" must be \"key\" or \"password\""
            ))
        })?,
        _ => {
            return Err(SchemaError::Invalid(format!(
                "Invalid connection at index {index}: \"authType\" must be \"key\" or \"password\""
            )))
        }
    };

    Ok(ConnectionConfig {
        id: required_string(record, "id", index)?,
        name: required_string(record, "name", index)?,
        host: required_string(record, "host", index)?,
        port,
        username: required_string(record, "username", index)?,
        auth_type,
        private_key_path: optional_string(record, "privateKeyPath", index)?,
        passphrase: optional_secret(record, "passphrase", index)?,
        password: optional_secret(record, "password", index)?,
        created_at: optional_string(record, "createdAt", index)?
            .unwrap_or_else(|| DEFAULT_CREATED_AT.to_string()),
        last_connected_at: optional_string(record, "lastConnectedAt", index)?,
    })
}

/// Parse and validate JSON config. Malformed data is an error so a corrupt
/// file can never be silently replaced with an empty list.
pub fn parse_connections(raw: &str) -> Result<Vec<ConnectionConfig>, SchemaError> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| SchemaError::InvalidJson(e.to_string()))?;
    let Value::Array(entries) = parsed else {
        return Err(SchemaError::NotArray);
    };

    let connections = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| parse_connection(entry, index))
        .collect::<Result<Vec<_>, _>>()?;

    let mut seen = HashSet::new();
    for connection in &connections {
        if !seen.insert(connection.id.clone()) {
            return Err(SchemaError::Invalid(format!(
                "Invalid connection config: duplicate id \"{}\"",
                connection.id
            )));
        }
    }
    Ok(connections)
}

/// Remove in-memory credentials from a connection.
pub fn strip_secrets(connection: &ConnectionConfig) -> ConnectionConfig {
    let mut stripped = connection.clone();
    stripped.password = None;
    stripped.passphrase = None;
    stripped
}

/// Serialize connections with secrets stripped; keys are omitted, never null.
pub fn serialize_connections(
    connections: &[ConnectionConfig],
) -> Result<String, serde_json::Error> {
    let stripped: Vec<ConnectionConfig> = connections.iter().map(strip_secrets).collect();
    serde_json::to_string_pretty(&stripped)
}

pub fn has_stored_secrets(connection: &ConnectionConfig) -> bool {
    connection.password.is_some() || connection.passphrase.is_some()
}
