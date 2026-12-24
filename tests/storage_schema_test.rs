use rust_ssh::storage::schema::{
    has_stored_secrets, parse_connections, serialize_connections, strip_secrets,
};
use rust_ssh::types::{AuthType, ConnectionConfig};
use serde_json::json;

fn valid_json() -> serde_json::Value {
    json!({
        "id": "conn-1",
        "name": "Example",
        "host": "example.com",
        "port": 22,
        "username": "root",
        "authType": "password",
        "password": "hunter2",
        "createdAt": "2026-11-02T00:00:00.000Z"
    })
}

#[test]
fn keeps_legacy_credentials_in_memory_for_migration() {
    let raw = serde_json::to_string(&json!([valid_json()])).unwrap();
    let parsed = parse_connections(&raw).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].password.as_deref(), Some("hunter2"));
    assert_eq!(parsed[0].port, 22);
    assert_eq!(parsed[0].auth_type, AuthType::Password);
    assert_eq!(parsed[0].created_at, "2026-11-02T00:00:00.000Z");
}

#[test]
fn accepts_numeric_strings_for_legacy_ports() {
    let mut value = valid_json();
    value["port"] = json!("2222");
    let parsed = parse_connections(&serde_json::to_string(&json!([value])).unwrap()).unwrap();
    assert_eq!(parsed[0].port, 2222);

    let mut spaced = valid_json();
    spaced["port"] = json!(" 22 ");
    let parsed = parse_connections(&serde_json::to_string(&json!([spaced])).unwrap()).unwrap();
    assert_eq!(parsed[0].port, 22);
}

#[test]
fn accepts_port_boundaries() {
    for port in [1u16, 65535] {
        let mut value = valid_json();
        value["port"] = json!(port);
        let parsed = parse_connections(&serde_json::to_string(&json!([value])).unwrap()).unwrap();
        assert_eq!(parsed[0].port, port);
    }
}

#[test]
fn rejects_malformed_json_and_non_array_config() {
    let err = parse_connections("{not json").unwrap_err();
    assert!(err.to_string().contains("not valid JSON"));
    let err = parse_connections("{}").unwrap_err();
    assert!(err.to_string().contains("JSON array"));
    let err = parse_connections("null").unwrap_err();
    assert!(err.to_string().contains("JSON array"));
}

#[test]
fn rejects_invalid_ports() {
    for port in [
        json!(70000),
        json!(0),
        json!(true),
        json!([22]),
        json!("22abc"),
        json!("22.9"),
        json!(null),
        json!(22.9),
        json!(-1),
        json!(""),
    ] {
        let mut value = valid_json();
        value["port"] = port.clone();
        let raw = serde_json::to_string(&json!([value])).unwrap();
        let err = parse_connections(&raw).unwrap_err();
        assert!(
            err.to_string().contains("port"),
            "port {port} should be rejected with a port error, got {err}"
        );
    }
}

#[test]
fn rejects_duplicate_ids() {
    let mut second = valid_json();
    second["name"] = json!("Duplicate");
    let raw = serde_json::to_string(&json!([valid_json(), second])).unwrap();
    let err = parse_connections(&raw).unwrap_err();
    assert!(err.to_string().contains("duplicate id"));
}

#[test]
fn rejects_missing_required_fields_and_bad_auth_type() {
    for field in ["id", "name", "host", "username"] {
        let mut value = valid_json();
        value[field] = json!("");
        let raw = serde_json::to_string(&json!([value])).unwrap();
        let err = parse_connections(&raw).unwrap_err();
        assert!(err.to_string().contains(field), "{err}");
    }

    for auth in [json!("agent"), json!(null), json!(1)] {
        let mut value = valid_json();
        value["authType"] = auth;
        let raw = serde_json::to_string(&json!([value])).unwrap();
        let err = parse_connections(&raw).unwrap_err();
        assert!(err.to_string().contains("authType"));
    }

    let err = parse_connections("[1]").unwrap_err();
    assert!(err.to_string().contains("expected an object"));
}

#[test]
fn optional_fields_default_and_empty_secrets_are_none() {
    let mut value = valid_json();
    value.as_object_mut().unwrap().remove("createdAt");
    value["password"] = json!("");
    value["passphrase"] = json!("");
    let parsed = parse_connections(&serde_json::to_string(&json!([value])).unwrap()).unwrap();
    assert_eq!(parsed[0].created_at, "1970-01-01T00:00:00.000Z");
    assert_eq!(parsed[0].password, None);
    assert_eq!(parsed[0].passphrase, None);
    assert_eq!(parsed[0].last_connected_at, None);
    assert_eq!(parsed[0].private_key_path, None);
}

#[test]
fn rejects_non_string_optional_fields() {
    let mut value = valid_json();
    value["privateKeyPath"] = json!(5);
    let err = parse_connections(&serde_json::to_string(&json!([value])).unwrap()).unwrap_err();
    assert!(err.to_string().contains("privateKeyPath"));
}

#[test]
fn serialize_connections_never_writes_passwords_or_passphrases() {
    let mut connection = ConnectionConfig::new(
        "conn-1",
        "Example",
        "example.com",
        22,
        "root",
        AuthType::Key,
    );
    connection.private_key_path = Some("~/.ssh/id_ed25519".to_string());
    connection.passphrase = Some("key-secret".to_string());
    connection.password = Some("hunter2".to_string());
    assert!(has_stored_secrets(&connection));
    let stripped = strip_secrets(&connection);
    assert!(!has_stored_secrets(&stripped));

    let raw = serialize_connections(&[connection]).unwrap();
    assert!(!raw.contains("hunter2"));
    assert!(!raw.contains("key-secret"));
    assert!(!raw.contains("\"password\""));
    assert!(!raw.contains("\"passphrase\""));
    assert!(raw.contains("\"privateKeyPath\""));
    assert!(raw.contains("\"authType\": \"key\""));
    assert!(raw.contains("\"createdAt\""));
    assert!(!raw.contains("null"));
    // Pretty-printed with 2-space indentation and 2-space array item indent.
    assert!(raw.contains("\n  {\n    \"id\""), "{raw}");
}
