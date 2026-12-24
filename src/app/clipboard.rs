//! Clipboard helpers: visible selection text, paste normalisation, and a
//! small abstraction over the system clipboard for testability.

use crate::logging::log_debug;
use crate::types::{StatusKind, StatusMessage};

/// One fragment (renderable/terminal) participating in a drag selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionFragment {
    /// Visibility of the fragment itself.
    pub visible: bool,
    /// Visibility of every ancestor, from nearest to root. Any `false` hides
    /// the fragment even when its own `visible` flag is still `true`.
    pub ancestor_visible: Vec<bool>,
    pub text: String,
}

impl SelectionFragment {
    pub fn new(visible: bool, ancestor_visible: &[bool], text: impl Into<String>) -> Self {
        Self {
            visible,
            ancestor_visible: ancestor_visible.to_vec(),
            text: text.into(),
        }
    }

    /// True only when the node and every ancestor is visible.
    pub fn is_visible_in_scene(&self) -> bool {
        self.visible && self.ancestor_visible.iter().all(|v| *v)
    }
}

/// Return the text of visible fragments and mutate the selection so hidden
/// fragments are dropped, mirroring `getVisibleSelectionText`.
pub fn get_visible_selection_text(selection: &mut Vec<SelectionFragment>) -> String {
    selection.retain(SelectionFragment::is_visible_in_scene);
    selection
        .iter()
        .map(|fragment| fragment.text.as_str())
        .collect()
}

/// Normalise clipboard text for a remote shell: CRLF/CR become LF and trailing
/// newlines are dropped so paste does not execute immediately.
pub fn normalize_paste_bytes(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    crate::terminal::input::normalize_paste_text(&text)
}

pub fn normalize_paste_str(text: &str) -> String {
    crate::terminal::input::normalize_paste_text(text)
}

/// Result of reading the system clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    Text(String),
    Empty,
    Unsupported,
    TimedOut,
    Failed,
}

/// Clipboard backend injected into `App` (real system clipboard in `main`).
pub trait ClipboardOps: Send + Sync {
    fn write_text(&self, text: &str) -> Result<(), String>;
    fn read(&self) -> ReadOutcome;
}

/// OS clipboard backed by `arboard`.
#[derive(Default)]
pub struct SystemClipboard;

impl SystemClipboard {
    pub fn new() -> Self {
        Self
    }
}

impl ClipboardOps for SystemClipboard {
    fn write_text(&self, text: &str) -> Result<(), String> {
        let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        clipboard
            .set_text(text.to_string())
            .map_err(|e| e.to_string())
    }

    fn read(&self) -> ReadOutcome {
        let mut clipboard = match arboard::Clipboard::new() {
            Ok(clipboard) => clipboard,
            Err(arboard::Error::ClipboardNotSupported) => return ReadOutcome::Unsupported,
            Err(_) => return ReadOutcome::Failed,
        };
        match clipboard.get_text() {
            Ok(text) if text.is_empty() => ReadOutcome::Empty,
            Ok(text) => ReadOutcome::Text(text),
            Err(arboard::Error::ClipboardNotSupported) => ReadOutcome::Unsupported,
            Err(arboard::Error::ContentNotAvailable) => ReadOutcome::Empty,
            Err(_) => ReadOutcome::Failed,
        }
    }
}

/// Copy text and return the status message to show (`None` for empty text).
pub fn copy_to_clipboard(clipboard: &dyn ClipboardOps, text: &str) -> Option<StatusMessage> {
    if text.is_empty() {
        return None;
    }
    log_debug(
        "app",
        &format!("[COPY] copying {} chars", text.chars().count()),
    );
    match clipboard.write_text(text) {
        Ok(()) => Some(StatusMessage::new(
            "Copied to clipboard",
            StatusKind::Success,
        )),
        Err(err) => {
            log_debug("app", &format!("[COPY] writeText failed: {err}"));
            Some(StatusMessage::new("Copy failed", StatusKind::Error))
        }
    }
}

/// Interpret a clipboard read outcome. Returns `(Some(text), None)` for usable
/// text or `(None, Some(status))` for a failure/empty condition.
pub fn handle_read_outcome(outcome: ReadOutcome) -> (Option<String>, Option<StatusMessage>) {
    match outcome {
        ReadOutcome::Text(text) => {
            let normalized = normalize_paste_str(&text);
            if normalized.is_empty() {
                (
                    None,
                    Some(StatusMessage::new(
                        "Clipboard is empty",
                        StatusKind::Warning,
                    )),
                )
            } else {
                (Some(normalized), None)
            }
        }
        ReadOutcome::Empty => (
            None,
            Some(StatusMessage::new(
                "Clipboard is empty",
                StatusKind::Warning,
            )),
        ),
        ReadOutcome::Unsupported => (
            None,
            Some(StatusMessage::new(
                "Clipboard unsupported",
                StatusKind::Error,
            )),
        ),
        ReadOutcome::TimedOut => (
            None,
            Some(StatusMessage::new(
                "Clipboard read timed out",
                StatusKind::Error,
            )),
        ),
        ReadOutcome::Failed => (
            None,
            Some(StatusMessage::new(
                "Clipboard read failed",
                StatusKind::Error,
            )),
        ),
    }
}
