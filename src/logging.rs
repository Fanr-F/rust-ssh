//! File-only logging with 2 MiB rotation, redaction and opt-in I/O previews.
//!
//! Nothing in this module ever writes to stdout or stderr: the TUI owns the
//! terminal and log output must not corrupt it.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

use chrono::{SecondsFormat, Utc};
use regex::Regex;

pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
pub const LOG_IO_PREVIEW_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

impl LogLevel {
    pub const ALL: [LogLevel; 6] = [
        LogLevel::Trace,
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warning,
        LogLevel::Error,
        LogLevel::Fatal,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "trace" => Some(LogLevel::Trace),
            "debug" => Some(LogLevel::Debug),
            "info" => Some(LogLevel::Info),
            "warning" => Some(LogLevel::Warning),
            "error" => Some(LogLevel::Error),
            "fatal" => Some(LogLevel::Fatal),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warning => "warning",
            LogLevel::Error => "error",
            LogLevel::Fatal => "fatal",
        }
    }

    fn upper(self) -> &'static str {
        match self {
            LogLevel::Trace => "TRACE",
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warning => "WARNING",
            LogLevel::Error => "ERROR",
            LogLevel::Fatal => "FATAL",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLogLevel {
    pub level: LogLevel,
    pub warning: Option<String>,
}

/// Parse `--log-level <value>` from CLI args.
/// Unknown or missing values fall back to `info` and return a warning.
pub fn parse_log_level(args: &[String]) -> ParsedLogLevel {
    let Some(index) = args.iter().position(|a| a == "--log-level") else {
        return ParsedLogLevel {
            level: LogLevel::Info,
            warning: None,
        };
    };
    let Some(raw) = args.get(index + 1) else {
        return ParsedLogLevel {
            level: LogLevel::Info,
            warning: Some("Missing value for --log-level; using \"info\".".to_string()),
        };
    };
    match LogLevel::parse(raw) {
        Some(level) => ParsedLogLevel {
            level,
            warning: None,
        },
        None => ParsedLogLevel {
            level: LogLevel::Info,
            warning: Some(format!("Unknown log level \"{raw}\"; using \"info\".")),
        },
    }
}

/// Default level when `--log-level` was not supplied: `debug` when `DEBUG` is
/// set (non-empty), otherwise `info`.
pub fn default_level_from_debug_env(debug_value: Option<&str>) -> LogLevel {
    match debug_value {
        Some(v) if !v.is_empty() => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

static RE_SECRET_KV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(password|passwd|passphrase|token|secret|api[_-]?key)\b(\s*[:=]\s*)([^\s]+)")
        .expect("valid secret regex")
});
static RE_SSHPASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(sshpass\s+-p\s+)(\S+)").expect("valid sshpass regex"));
static RE_BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Bearer\s+)([A-Za-z0-9._~+/=-]+)").expect("valid bearer regex")
});
static RE_ANSI_CSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").expect("valid ansi regex"));

/// Mask common secret shapes before writing to disk.
pub fn redact_sensitive(text: &str) -> String {
    let text = RE_SECRET_KV.replace_all(text, "${1}${2}***");
    let text = RE_SSHPASS.replace_all(&text, "${1}***");
    let text = RE_BEARER.replace_all(&text, "${1}***");
    text.into_owned()
}

/// Remove ANSI CSI sequences, replace non-printable characters with `·`,
/// redact secrets and truncate to 500 characters.
pub fn preview_io(data: &[u8]) -> String {
    let raw = String::from_utf8_lossy(data);
    let without_ansi = RE_ANSI_CSI.replace_all(&raw, "");
    let mut sanitized = String::with_capacity(without_ansi.len());
    for ch in without_ansi.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || (' '..='~').contains(&ch) {
            sanitized.push(ch);
        } else {
            sanitized.push('·');
        }
    }
    let redacted = redact_sensitive(&sanitized);
    redacted.chars().take(LOG_IO_PREVIEW_LIMIT).collect()
}

/// `true` when an I/O preview env variable enables previews.
pub fn io_preview_enabled_from_values(
    rust_value: Option<&str>,
    legacy_value: Option<&str>,
) -> bool {
    rust_value == Some("1") || legacy_value == Some("1")
}

pub fn format_log_line(timestamp_ms: i64, level: LogLevel, module: &str, message: &str) -> String {
    let ts = chrono::DateTime::from_timestamp_millis(timestamp_ms)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp_millis(0).expect("epoch"));
    let ts = ts.to_rfc3339_opts(SecondsFormat::Millis, true);
    let module = if module.starts_with("rust-ssh.") || module == "rust-ssh" {
        module.to_string()
    } else {
        format!("rust-ssh.{module}")
    };
    // `[INFO   ]`: upper-case and left aligned in 7 columns.
    format!("[{ts}] [{:<7}] [{module}] {message}\n", level.upper())
}

struct FileState {
    file: Option<File>,
    bytes: u64,
}

pub struct FileLogger {
    path: PathBuf,
    backup_path: PathBuf,
    level: LogLevel,
    io_preview: bool,
    max_bytes: u64,
    state: Mutex<FileState>,
}

impl FileLogger {
    /// Create the parent directory and private log file, rotating first when
    /// the file already exceeds the limit. Failures are deliberately silent:
    /// logging must never break the TUI.
    pub fn open(path: impl Into<PathBuf>, level: LogLevel, io_preview: bool) -> Self {
        let path = path.into();
        let backup_path = PathBuf::from(format!("{}.1", path.display()));
        let logger = Self {
            path,
            backup_path,
            level,
            io_preview,
            max_bytes: MAX_LOG_BYTES,
            state: Mutex::new(FileState {
                file: None,
                bytes: 0,
            }),
        };
        logger.initialize();
        logger
    }

    fn initialize(&self) {
        ensure_private_dir(self.path.parent().unwrap_or_else(|| Path::new(".")));
        let _ = self.rotate_if_needed_locked_path();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.file = open_private_append(&self.path);
        state.bytes = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
    }

    fn rotate_if_needed_locked_path(&self) -> bool {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size <= self.max_bytes {
            return false;
        }
        let _ = fs::remove_file(&self.backup_path);
        let _ = fs::rename(&self.path, &self.backup_path);
        true
    }

    fn reopen_locked(&self, state: &mut FileState) {
        state.file = None;
        let _ = fs::remove_file(&self.backup_path);
        let _ = fs::rename(&self.path, &self.backup_path);
        state.file = open_private_append(&self.path);
        state.bytes = 0;
    }

    pub fn level(&self) -> LogLevel {
        self.level
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_enabled(&self, level: LogLevel) -> bool {
        level >= self.level
    }

    pub fn log(&self, level: LogLevel, module: &str, message: &str) {
        if !self.is_enabled(level) {
            return;
        }
        let line = format_log_line(Utc::now().timestamp_millis(), level, module, message);
        self.write_line(&line);
    }

    fn write_line(&self, line: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.bytes > self.max_bytes {
            self.reopen_locked(&mut state);
        } else if state.file.is_none() {
            state.file = open_private_append(&self.path);
            state.bytes = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        }
        let Some(file) = state.file.as_mut() else {
            return;
        };
        if file.write_all(line.as_bytes()).is_err() {
            state.file = None;
            return;
        }
        let _ = file.flush();
        state.bytes = state.bytes.saturating_add(line.len() as u64);
    }

    /// Log an I/O preview only when the logger allows debug output and the
    /// I/O preview switch is enabled. Returns `true` when a line was emitted.
    pub fn log_io(&self, direction: &str, data: &[u8]) -> bool {
        if !self.is_enabled(LogLevel::Debug) || !self.io_preview {
            return false;
        }
        let preview = preview_io(data);
        self.log(
            LogLevel::Debug,
            "io",
            &format!("[{direction}] ({}B): {preview}", data.len()),
        );
        true
    }

    pub fn log_io_if_enabled(&self, direction: &str, data: &[u8], preview: bool) -> bool {
        if !preview {
            return false;
        }
        self.log_io(direction, data)
    }
}

fn ensure_private_dir(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
}

fn open_private_append(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Some(file)
}

static GLOBAL_LOGGER: OnceLock<FileLogger> = OnceLock::new();

pub fn init_global_logger(
    path: impl Into<PathBuf>,
    level: LogLevel,
    io_preview: bool,
) -> &'static FileLogger {
    let logger = FileLogger::open(path, level, io_preview);
    let _ = GLOBAL_LOGGER.set(logger);
    GLOBAL_LOGGER
        .get_or_init(|| FileLogger::open(std::env::temp_dir().join("rust-ssh.log"), level, false))
}

pub fn global_logger() -> Option<&'static FileLogger> {
    GLOBAL_LOGGER.get()
}

pub fn log_message(level: LogLevel, module: &str, message: &str) {
    if let Some(logger) = global_logger() {
        logger.log(level, module, message);
    }
}

pub fn log_trace(module: &str, message: &str) {
    log_message(LogLevel::Trace, module, message);
}
pub fn log_debug(module: &str, message: &str) {
    log_message(LogLevel::Debug, module, message);
}
pub fn log_info(module: &str, message: &str) {
    log_message(LogLevel::Info, module, message);
}
pub fn log_warn(module: &str, message: &str) {
    log_message(LogLevel::Warning, module, message);
}
pub fn log_error(module: &str, message: &str) {
    log_message(LogLevel::Error, module, message);
}

pub fn log_io_global(direction: &str, data: &[u8]) {
    if let Some(logger) = global_logger() {
        logger.log_io(direction, data);
    }
}
