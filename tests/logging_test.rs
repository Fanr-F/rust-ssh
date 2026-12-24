use std::fs;

use rust_ssh::logging::{
    default_level_from_debug_env, format_log_line, io_preview_enabled_from_values, parse_log_level,
    preview_io, redact_sensitive, FileLogger, LogLevel, MAX_LOG_BYTES,
};
use rust_ssh::types::{AuthType, ConnectionConfig};

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parse_log_level_defaults_to_info_without_flag() {
    let parsed = parse_log_level(&args(&[]));
    assert_eq!(parsed.level, LogLevel::Info);
    assert_eq!(parsed.warning, None);
}

#[test]
fn parse_log_level_accepts_every_supported_level() {
    for level in LogLevel::ALL {
        let parsed = parse_log_level(&args(&["--log-level", level.as_str()]));
        assert_eq!(parsed.level, level);
        assert_eq!(parsed.warning, None);
    }
}

#[test]
fn parse_log_level_is_case_insensitive() {
    let parsed = parse_log_level(&args(&["--log-level", "DEBUG"]));
    assert_eq!(parsed.level, LogLevel::Debug);
}

#[test]
fn parse_log_level_falls_back_and_warns_on_unknown_or_missing() {
    let unknown = parse_log_level(&args(&["--log-level", "verbose"]));
    assert_eq!(unknown.level, LogLevel::Info);
    assert_eq!(
        unknown.warning.as_deref(),
        Some("Unknown log level \"verbose\"; using \"info\".")
    );

    let missing = parse_log_level(&args(&["--log-level"]));
    assert_eq!(missing.level, LogLevel::Info);
    assert!(missing
        .warning
        .as_deref()
        .unwrap_or_default()
        .contains("Missing value"));
}

#[test]
fn debug_env_only_changes_default_level() {
    assert_eq!(default_level_from_debug_env(None), LogLevel::Info);
    assert_eq!(default_level_from_debug_env(Some("")), LogLevel::Info);
    assert_eq!(default_level_from_debug_env(Some("1")), LogLevel::Debug);
}

#[test]
fn redact_sensitive_masks_common_secret_shapes() {
    assert_eq!(redact_sensitive("password=hunter2"), "password=***");
    assert_eq!(redact_sensitive("PASSWORD: hunter2"), "PASSWORD: ***");
    assert_eq!(redact_sensitive("token=abc123"), "token=***");
    assert_eq!(redact_sensitive("api_key = sk-test"), "api_key = ***");
    assert_eq!(
        redact_sensitive("sshpass -p hunter2 ssh host"),
        "sshpass -p *** ssh host"
    );
    assert_eq!(
        redact_sensitive("Authorization: Bearer abc.def"),
        "Authorization: Bearer ***"
    );
    assert_eq!(
        redact_sensitive("$ ls -la\nsrc  package.json"),
        "$ ls -la\nsrc  package.json"
    );
    assert_eq!(redact_sensitive("passphrase: secret"), "passphrase: ***");
    assert_eq!(redact_sensitive("secret=abc"), "secret=***");
}

#[test]
fn preview_io_strips_ansi_redacts_and_sanitizes() {
    let raw = b"\x1b[31mpassword=hunter2\x1b[0m \x01ok";
    let preview = preview_io(raw);
    assert!(!preview.contains('\x1b'));
    assert!(preview.contains("password=***"));
    assert!(!preview.contains("hunter2"));
    assert!(preview.contains('·'));
    assert!(preview.contains("ok"));
}

#[test]
fn preview_io_truncates_to_500_chars() {
    let raw = "a".repeat(900);
    let preview = preview_io(raw.as_bytes());
    assert_eq!(preview.chars().count(), 500);
}

#[test]
fn io_preview_switch_accepts_both_env_names() {
    assert!(io_preview_enabled_from_values(Some("1"), None));
    assert!(io_preview_enabled_from_values(None, Some("1")));
    assert!(!io_preview_enabled_from_values(Some("0"), Some("0")));
    assert!(!io_preview_enabled_from_values(None, None));
}

#[test]
fn log_line_format_matches_documented_shape() {
    // 2027-01-01T01:02:03.456Z
    let millis = 1_798_765_323_456;
    let line = format_log_line(millis, LogLevel::Info, "ssh-auth", "hello");
    assert_eq!(
        line,
        "[2027-01-01T01:02:03.456Z] [INFO   ] [rust-ssh.ssh-auth] hello\n"
    );
    let warn = format_log_line(millis, LogLevel::Warning, "rust-ssh.x", "w");
    assert!(warn.contains("[WARNING] [rust-ssh.x] w"));
    let fatal = format_log_line(millis, LogLevel::Fatal, "m", "f");
    assert!(fatal.contains("[FATAL  ] [rust-ssh.m] f"));
}

#[test]
fn file_logger_writes_privacy_and_respects_levels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rust-ssh.log");
    let logger = FileLogger::open(&path, LogLevel::Info, false);
    logger.log(LogLevel::Debug, "app", "hidden debug");
    logger.log(LogLevel::Info, "app", "visible info");
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("hidden debug"));
    assert!(raw.contains("[INFO   ] [rust-ssh.app] visible info"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn file_logger_io_previews_require_debug_and_switch() {
    let dir = tempfile::tempdir().unwrap();
    let off_path = dir.path().join("off.log");
    let off = FileLogger::open(&off_path, LogLevel::Debug, false);
    assert!(!off.log_io("IN", b"password=x"));
    assert!(!off_path.exists() || fs::read_to_string(&off_path).unwrap().is_empty());

    let info_path = dir.path().join("info.log");
    let info = FileLogger::open(&info_path, LogLevel::Info, true);
    assert!(!info.log_io("IN", b"hello"));

    let on_path = dir.path().join("on.log");
    let on = FileLogger::open(&on_path, LogLevel::Debug, true);
    assert!(on.log_io("OUT", b"password=hunter2 \x1b[31mred\x1b[0m"));
    let raw = fs::read_to_string(&on_path).unwrap();
    assert!(raw.contains("[DEBUG  ] [rust-ssh.io] [OUT]"));
    assert!(raw.contains("password=***"));
    assert!(!raw.contains("hunter2"));
    assert!(!raw.contains('\x1b'));
}

#[test]
fn file_logger_rotates_at_startup_and_runtime_keeping_one_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rust-ssh.log");
    let backup = dir.path().join("rust-ssh.log.1");

    // Startup rotation: pre-existing oversized file is moved to .1.
    fs::write(&path, vec![b'x'; (MAX_LOG_BYTES + 1) as usize]).unwrap();
    let logger = FileLogger::open(&path, LogLevel::Info, false);
    assert!(backup.exists());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);

    // Runtime rotation: fill the active file, then log one more line.
    let big = "y".repeat(100_000);
    #[allow(clippy::reversed_empty_ranges)]
    for _ in 0..21 {
        logger.log(LogLevel::Info, "app", &big);
    }
    assert!(fs::metadata(&path).unwrap().len() > MAX_LOG_BYTES);
    logger.log(LogLevel::Info, "app", "after-rotation");
    let backup_raw = fs::read_to_string(&backup).unwrap();
    let active_raw = fs::read_to_string(&path).unwrap();
    assert!(!backup_raw.contains("after-rotation"));
    assert!(active_raw.contains("after-rotation"));
    assert!(active_raw.len() < 10_000);
    assert!(fs::read_dir(dir.path()).unwrap().count() == 2);
}

#[test]
fn connection_debug_redacts_secrets() {
    let mut config = ConnectionConfig::new("id", "Prod", "example.com", 22, "root", AuthType::Key);
    config.password = Some("hunter2".to_string());
    config.passphrase = Some("key-secret".to_string());
    let text = format!("{config:?}");
    assert!(!text.contains("hunter2"));
    assert!(!text.contains("key-secret"));
    assert!(text.contains("<redacted>"));
}
