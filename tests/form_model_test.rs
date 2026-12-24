use rust_ssh::types::{AuthType, ConnectionConfig};
use rust_ssh::ui::form_model::{
    build_connection_config, create_form_state, mask_password, mask_password_display,
    parse_port_input, validate_form, FormState,
};
use rust_ssh::ui::password_field::{
    apply_password_key, apply_password_paste, is_printable_password_key, PasswordEdit,
    PasswordKeyInput,
};

fn press(edit: &PasswordEdit, name: &str, sequence: Option<&str>) -> PasswordEdit {
    apply_password_key(edit, &PasswordKeyInput::key(name, sequence))
}

#[test]
fn creates_defaults_for_a_new_connection() {
    let state = create_form_state(None);
    assert_eq!(
        state,
        FormState {
            name: String::new(),
            host: String::new(),
            port: "22".to_string(),
            username: String::new(),
            auth_type: AuthType::Key,
            private_key_path: "~/.ssh/id_ed25519".to_string(),
            passphrase: String::new(),
            password: String::new(),
        }
    );
}

#[test]
fn hydrates_an_existing_connection_without_dropping_secrets() {
    let mut existing =
        ConnectionConfig::new("c1", "Prod", "example.com", 2222, "root", AuthType::Key);
    existing.private_key_path = Some("~/.ssh/id_ed25519".to_string());
    existing.passphrase = Some("secret".to_string());
    existing.created_at = "2026-01-01T00:00:00.000Z".to_string();

    let state = create_form_state(Some(&existing));
    assert_eq!(state.port, "2222");
    assert_eq!(state.passphrase, "secret");
    assert_eq!(state.name, "Prod");
    assert_eq!(state.private_key_path, "~/.ssh/id_ed25519");
}

#[test]
fn validates_required_fields_port_range_and_password_auth() {
    let mut state = create_form_state(None);
    assert_eq!(
        validate_form(&state),
        vec![
            "Name is required".to_string(),
            "Host is required".to_string(),
            "Username is required".to_string()
        ]
    );

    state.name = "box".to_string();
    state.host = "h".to_string();
    state.username = "u".to_string();
    state.port = "70000".to_string();
    state.auth_type = AuthType::Password;
    assert_eq!(
        validate_form(&state),
        vec![
            "Port must be a number between 1 and 65535".to_string(),
            "Password is required when auth type is Password".to_string()
        ]
    );
    state.password = "pw".to_string();
    state.port = "22".to_string();
    assert!(validate_form(&state).is_empty());
}

#[test]
fn builds_trimmed_config_and_keeps_existing_id_and_timestamps() {
    let mut existing =
        ConnectionConfig::new("c1", "Old", "old.example.com", 22, "root", AuthType::Key);
    existing.created_at = "2026-01-01T00:00:00.000Z".to_string();
    existing.last_connected_at = Some("2026-02-01T00:00:00.000Z".to_string());

    let mut state = create_form_state(Some(&existing));
    state.name = "  New  ".to_string();
    state.host = " new.example.com ".to_string();
    state.username = " admin ".to_string();
    state.auth_type = AuthType::Password;
    state.password = "pw".to_string();

    let config = build_connection_config(&state, Some(&existing)).unwrap();
    assert_eq!(config.id, "c1");
    assert_eq!(config.name, "New");
    assert_eq!(config.host, "new.example.com");
    assert_eq!(config.port, 22);
    assert_eq!(config.username, "admin");
    assert_eq!(config.auth_type, AuthType::Password);
    assert_eq!(config.private_key_path, None);
    assert_eq!(config.passphrase, None);
    assert_eq!(config.password.as_deref(), Some("pw"));
    assert_eq!(config.created_at, "2026-01-01T00:00:00.000Z");
    assert_eq!(
        config.last_connected_at.as_deref(),
        Some("2026-02-01T00:00:00.000Z")
    );
}

#[test]
fn key_auth_builds_defaults_and_optional_passphrase() {
    let mut state = create_form_state(None);
    state.name = "box".to_string();
    state.host = "h".to_string();
    state.username = "u".to_string();
    state.private_key_path.clear();
    state.passphrase = "phrase".to_string();

    let config = build_connection_config(&state, None).unwrap();
    assert_eq!(
        config.private_key_path.as_deref(),
        Some("~/.ssh/id_ed25519")
    );
    assert_eq!(config.passphrase.as_deref(), Some("phrase"));
    assert_eq!(config.password, None);
    assert!(!config.id.is_empty());
    assert!(config.created_at.ends_with('Z'));

    state.passphrase.clear();
    let config = build_connection_config(&state, None).unwrap();
    assert_eq!(config.passphrase, None);
}

#[test]
fn new_configs_get_distinct_uuids() {
    let mut state = create_form_state(None);
    state.name = "box".to_string();
    state.host = "h".to_string();
    state.username = "u".to_string();
    let a = build_connection_config(&state, None).unwrap();
    let b = build_connection_config(&state, None).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(a.id.len(), 36);
    assert_eq!(a.id.chars().filter(|c| *c == '-').count(), 4);
}

#[test]
fn rejects_invalid_state_when_building_a_config() {
    assert!(build_connection_config(&create_form_state(None), None).is_none());
}

#[test]
fn parses_ports_strictly() {
    assert_eq!(parse_port_input("22"), Some(22));
    assert_eq!(parse_port_input(" 1 "), Some(1));
    assert_eq!(parse_port_input("65535"), Some(65535));
    for bad in [
        "0", "65536", "22abc", "22.9", "", "  ", "-1", "1e3", "0x16", "+22", "٢٢",
    ] {
        assert_eq!(parse_port_input(bad), None, "port {bad:?} must be rejected");
    }
}

#[test]
fn rejects_dirty_ports_instead_of_truncating_them() {
    let mut state = create_form_state(None);
    state.name = "box".to_string();
    state.host = "h".to_string();
    state.port = "22abc".to_string();
    state.username = "u".to_string();
    state.private_key_path = "k".to_string();
    assert!(
        validate_form(&state).contains(&"Port must be a number between 1 and 65535".to_string())
    );
    assert!(build_connection_config(&state, None).is_none());

    state.port = "22.9".to_string();
    assert!(build_connection_config(&state, None).is_none());

    state.port = "2222".to_string();
    assert_eq!(build_connection_config(&state, None).unwrap().port, 2222);
}

#[test]
fn masks_passwords_with_reference_and_display_forms() {
    assert_eq!(mask_password("abc"), "???");
    assert_eq!(mask_password(""), " ");
    assert_eq!(mask_password_display("abc"), "•••");
    assert_eq!(mask_password_display(""), " ");
    assert_eq!(mask_password_display("密码a").chars().count(), 3);
}

#[test]
fn password_field_first_character_replaces_existing_value() {
    let edit = PasswordEdit::new("old");
    let next = press(&edit, "x", Some("x"));
    assert_eq!(
        next,
        PasswordEdit {
            password: "x".to_string(),
            cursor: 1,
            anchor: None,
            replace_on_type: false,
        }
    );
}

#[test]
fn password_field_moves_cursor_and_inserts_at_position() {
    let mut edit = PasswordEdit::new("abc");
    edit = press(&edit, "left", None);
    edit = press(&edit, "left", None);
    edit = press(&edit, "X", Some("X"));
    assert_eq!(edit.password, "aXbc");
    assert_eq!(edit.cursor, 2);
}

#[test]
fn password_field_backspace_on_first_keystroke_clears_whole_value() {
    let edit = press(&PasswordEdit::new("secret"), "backspace", None);
    assert_eq!(edit.password, "");
    assert_eq!(edit.cursor, 0);
    assert!(!edit.replace_on_type);
}

#[test]
fn password_field_delete_removes_character_under_cursor() {
    let mut edit = PasswordEdit::new("abc");
    edit = press(&edit, "home", None);
    edit = press(&edit, "delete", None);
    assert_eq!(edit.password, "bc");
    assert_eq!(edit.cursor, 0);
}

#[test]
fn password_field_delete_on_fresh_value_does_nothing() {
    let edit = PasswordEdit::new("abc");
    let next = press(&edit, "delete", None);
    assert_eq!(next.password, "abc");
    assert!(!next.replace_on_type);
}

#[test]
fn password_field_paste_strips_newlines_and_replaces_on_first_input() {
    let edit = PasswordEdit::new("old");
    let next = apply_password_paste(&edit, "a\r\nb\n");
    assert_eq!(next.password, "ab");
    assert_eq!(next.cursor, 2);
    assert!(!next.replace_on_type);
}

#[test]
fn password_field_paste_of_only_newlines_is_a_noop() {
    let edit = PasswordEdit::new("keep");
    let next = apply_password_paste(&edit, "\r\n");
    assert_eq!(next, edit);
}

#[test]
fn password_field_accepts_space_key() {
    let edit = PasswordEdit {
        password: "ab".to_string(),
        cursor: 2,
        anchor: None,
        replace_on_type: false,
    };
    let next = press(&edit, "space", Some(" "));
    assert_eq!(next.password, "ab ");
    assert_eq!(next.cursor, 3);
}

#[test]
fn password_field_rejects_control_keys_that_look_printable() {
    let edit = PasswordEdit::new("keep");
    let mut ctrl_a = PasswordKeyInput::key("a", Some("\x01"));
    ctrl_a.ctrl = true;
    let next = apply_password_key(&edit, &ctrl_a);
    assert_eq!(next, edit);

    // A bare single-character control sequence without ctrl is rejected too.
    let ctrl_seq = PasswordKeyInput::key("a", Some("\x01"));
    assert!(!is_printable_password_key(&ctrl_seq));
    assert_eq!(apply_password_key(&edit, &ctrl_seq), edit);

    let mut alt = PasswordKeyInput::key("x", Some("x"));
    alt.meta = true;
    assert!(!is_printable_password_key(&alt));
    assert!(!is_printable_password_key(&PasswordKeyInput::key(
        "left", None
    )));
    assert!(!is_printable_password_key(&PasswordKeyInput::key(
        "ab",
        Some("ab")
    )));
    assert!(is_printable_password_key(&PasswordKeyInput::key(
        "x",
        Some("x")
    )));
    assert!(is_printable_password_key(&PasswordKeyInput::key(
        "space",
        Some(" ")
    )));
    assert!(is_printable_password_key(&PasswordKeyInput::key(
        "密",
        Some("密")
    )));
}

#[test]
fn password_field_handles_unicode_and_clamps_stale_cursors() {
    let mut edit = PasswordEdit::new("密码");
    assert_eq!(edit.cursor, 2);
    edit = press(&edit, "left", None);
    edit = press(&edit, "x", Some("x"));
    assert_eq!(edit.password, "密x码");
    assert_eq!(edit.cursor, 2);
    edit = press(&edit, "right", None);
    edit = press(&edit, "right", None);
    assert_eq!(edit.cursor, 3);
    let stale = PasswordEdit {
        password: "ab".to_string(),
        cursor: 99,
        anchor: None,
        replace_on_type: false,
    };
    let next = press(&stale, "x", Some("x"));
    assert_eq!(next.password, "abx");
    assert_eq!(next.cursor, 3);
}

#[test]
fn password_field_end_home_and_insert_paste_at_cursor() {
    let mut edit = PasswordEdit::new("abcd");
    edit = press(&edit, "home", None);
    edit = apply_password_paste(&edit, "XY");
    assert_eq!(edit.password, "XYabcd");
    assert_eq!(edit.cursor, 2);
    edit = press(&edit, "end", None);
    assert_eq!(edit.cursor, 6);
}
