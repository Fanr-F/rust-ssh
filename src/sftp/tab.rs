//! SFTP dual-panel state machine, command planning and async executor.
//!
//! `SftpState` is synchronous and pure so keyboard/command semantics can be
//! tested without a network. `execute_plan` performs the async backend work
//! and returns a `CommandOutcome` that the App applies to the state.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::client::{is_transfer_cancelled, SftpClient};
use super::command::{
    common_prefix, complete_command_name, expand_local_tilde, has_trailing_separator,
    is_absolute_local_path, is_same_or_descendant_path, parse_command, path_display_name,
    resolve_command_path, resolve_completion_scope, resolve_download_target, resolve_local_path,
    resolve_mkdir_target, resolve_upload_target, CompletionScope,
};
use super::file_list::format_size;
use super::paths::{expand_remote_tilde, remote_parent_path, resolve_remote_path};
use super::types::{FileItem, PanelSide};
use crate::logging::log_error;
use crate::types::{StatusKind, StatusMessage};
use crate::ui::confirm_dialog::ConfirmRequest;

pub const REFRESH_TTL: std::time::Duration = std::time::Duration::from_secs(2);
pub const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
pub const CMD_HISTORY_LIMIT: usize = 100;
pub const HELP_LINE_DEFAULT: &str = " :command  upload download mkdir rm mv cd refresh hidden";
pub const HELP_LINE_TRANSFER: &str = " Esc cancels the running transfer";

/// Human-readable progress line, e.g. `Uploading a.txt 42% (420B/1.0K)`.
pub fn format_transfer_progress(label: &str, transferred: u64, total: u64) -> String {
    if total == 0 {
        return format!("{label} ({})", format_size(transferred));
    }
    let percent = ((transferred as u128 * 100) / total as u128).min(100);
    format!(
        "{label} {percent}% ({}/{})",
        format_size(transferred),
        format_size(total)
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelState {
    pub current_path: String,
    pub items: Vec<FileItem>,
    pub selected_index: usize,
    pub viewport_height: u16,
    pub scroll_offset: usize,
}

impl PanelState {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            current_path: path.into(),
            items: Vec::new(),
            selected_index: 0,
            viewport_height: 10,
            scroll_offset: 0,
        }
    }

    pub fn selected_item(&self) -> Option<&FileItem> {
        self.items.get(self.selected_index)
    }

    pub fn set_items(&mut self, items: Vec<FileItem>) {
        self.items = items;
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    /// Move selection by `delta`, clamped to the list. Keeps the selected row
    /// inside the viewport. Returns true when the selection changed.
    pub fn move_selection(&mut self, delta: i64) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let last = self.items.len().saturating_sub(1) as i64;
        let next = (self.selected_index as i64 + delta).clamp(0, last) as usize;
        if next == self.selected_index {
            self.ensure_visible();
            return false;
        }
        self.selected_index = next;
        self.ensure_visible();
        true
    }

    /// Page step equals viewport height - 1, at least 1.
    pub fn page_step(&self) -> i64 {
        i64::from(self.viewport_height.saturating_sub(1).max(1))
    }

    /// Clamp the viewport offset for the current item count and viewport.
    pub fn clamp_scroll(&mut self) {
        let height = usize::from(self.viewport_height.max(1));
        let max_offset = self.items.len().saturating_sub(height);
        self.scroll_offset = self.scroll_offset.min(max_offset);
    }

    /// Mouse-wheel scrolling: moves the viewport without changing selection.
    pub fn scroll_by(&mut self, delta: i64) {
        self.clamp_scroll();
        let height = usize::from(self.viewport_height.max(1));
        let max_offset = self.items.len().saturating_sub(height) as i64;
        self.scroll_offset = (self.scroll_offset as i64 + delta).clamp(0, max_offset) as usize;
    }

    pub fn ensure_visible(&mut self) {
        let height = usize::from(self.viewport_height.max(1));
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + height {
            self.scroll_offset = self.selected_index + 1 - height;
        }
        self.clamp_scroll();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Clone)]
pub struct TransferState {
    pub id: u64,
    pub cancel: CancellationToken,
    pub direction: TransferDirection,
    pub label: String,
    pub file_name: String,
    pub transferred: u64,
    pub total: u64,
}

impl std::fmt::Debug for TransferState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferState")
            .field("id", &self.id)
            .field("direction", &self.direction)
            .field("label", &self.label)
            .field("file_name", &self.file_name)
            .field("transferred", &self.transferred)
            .field("total", &self.total)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadLocalRequest {
    pub token: u64,
    pub path: String,
    pub hide_system: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadRemoteRequest {
    pub token: u64,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionCandidate {
    pub name: String,
    pub is_directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionRequest {
    pub id: u64,
    pub side: PanelSide,
    pub directory: String,
    pub prefix: String,
    pub token_prefix: String,
    pub parts: Vec<String>,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionStart {
    /// Command-name completion was handled synchronously, or there was no
    /// command line to complete.
    Handled,
    /// A directory listing is needed for path completion.
    Path(CompletionRequest),
}

pub struct SftpState {
    pub local: PanelState,
    pub remote: PanelState,
    pub active_side: PanelSide,
    pub cmd_mode: bool,
    pub cmd_buffer: String,
    /// Cursor position in characters (0..=char count).
    pub cmd_cursor: usize,
    pub cmd_history: Vec<String>,
    pub cmd_history_idx: usize,
    pub show_system_files: bool,
    pub remote_home: Option<String>,
    pub transfer: Option<TransferState>,
    next_transfer_id: u64,
    pub local_token: u64,
    pub remote_token: u64,
    pub last_refresh: Option<Instant>,
    pub pending_completion: Option<CompletionRequest>,
    completion_seq: u64,
    pub destroyed: bool,
    last_status: Option<StatusMessage>,
}

impl SftpState {
    pub fn new(local_path: impl Into<String>, remote_path: impl Into<String>) -> Self {
        Self {
            local: PanelState::new(local_path),
            remote: PanelState::new(remote_path),
            active_side: PanelSide::Remote,
            cmd_mode: false,
            cmd_buffer: String::new(),
            cmd_cursor: 0,
            cmd_history: Vec::new(),
            cmd_history_idx: 0,
            show_system_files: false,
            remote_home: None,
            transfer: None,
            next_transfer_id: 1,
            local_token: 0,
            remote_token: 0,
            last_refresh: None,
            pending_completion: None,
            completion_seq: 0,
            destroyed: false,
            last_status: None,
        }
    }

    pub fn with_remote_home(mut self, home: impl Into<String>) -> Self {
        self.remote_home = Some(home.into());
        self
    }

    pub fn panel(&self, side: PanelSide) -> &PanelState {
        match side {
            PanelSide::Local => &self.local,
            PanelSide::Remote => &self.remote,
        }
    }

    pub fn panel_mut(&mut self, side: PanelSide) -> &mut PanelState {
        match side {
            PanelSide::Local => &mut self.local,
            PanelSide::Remote => &mut self.remote,
        }
    }

    pub fn active_panel(&self) -> &PanelState {
        self.panel(self.active_side)
    }

    pub fn active_panel_mut(&mut self) -> &mut PanelState {
        self.panel_mut(self.active_side)
    }

    pub fn last_status(&self) -> Option<&StatusMessage> {
        self.last_status.as_ref()
    }

    pub fn take_status(&mut self) -> Option<StatusMessage> {
        self.last_status.take()
    }

    pub fn set_status(&mut self, status: StatusMessage) {
        self.last_status = Some(status);
    }

    // ------------------------------------------------------------------
    // Loading / navigation
    // ------------------------------------------------------------------

    pub fn begin_load_local(&mut self, path_override: Option<&str>) -> LoadLocalRequest {
        self.local_token = self.local_token.wrapping_add(1);
        let target = path_override.unwrap_or(&self.local.current_path);
        let resolved = resolve_local_path(&self.local.current_path, target);
        LoadLocalRequest {
            token: self.local_token,
            path: resolved,
            hide_system: !self.show_system_files,
        }
    }

    pub fn begin_load_remote(&mut self, path_override: Option<&str>) -> LoadRemoteRequest {
        self.remote_token = self.remote_token.wrapping_add(1);
        let target = path_override.unwrap_or(&self.remote.current_path);
        let expanded = if target == "~" || target.starts_with("~/") {
            expand_remote_tilde(target, self.remote_home.as_deref().unwrap_or(""))
        } else {
            target.to_string()
        };
        LoadRemoteRequest {
            token: self.remote_token,
            path: expanded,
        }
    }

    /// Begin refreshing both panels. Returns `None` when a non-forced refresh
    /// happens within the 2 second TTL.
    pub fn begin_refresh(
        &mut self,
        force: bool,
        now: Instant,
    ) -> Option<(LoadLocalRequest, LoadRemoteRequest)> {
        if !force
            && self
                .last_refresh
                .is_some_and(|t| now.saturating_duration_since(t) < REFRESH_TTL)
        {
            return None;
        }
        let local = self.begin_load_local(None);
        let remote = self.begin_load_remote(None);
        self.last_refresh = Some(now);
        Some((local, remote))
    }

    pub fn apply_local_load(
        &mut self,
        token: u64,
        path: &str,
        result: Result<Vec<FileItem>, String>,
    ) -> bool {
        if self.destroyed || token != self.local_token {
            return false;
        }
        match result {
            Ok(items) => {
                self.local.set_items(items);
                self.local.current_path = path.to_string();
                true
            }
            Err(message) => {
                self.last_status = Some(StatusMessage::error(format!("Error: {message}")));
                false
            }
        }
    }

    pub fn apply_remote_load(
        &mut self,
        token: u64,
        path: &str,
        result: Result<Vec<FileItem>, String>,
    ) -> bool {
        if self.destroyed || token != self.remote_token {
            return false;
        }
        match result {
            Ok(items) => {
                self.remote.set_items(items);
                self.remote.current_path = path.to_string();
                true
            }
            Err(message) => {
                self.last_status = Some(StatusMessage::error(format!("Error: {message}")));
                false
            }
        }
    }

    pub fn move_selection(&mut self, delta: i64) -> bool {
        self.active_panel_mut().move_selection(delta)
    }

    pub fn switch_panel(&mut self) {
        self.active_side = self.active_side.other();
        let label = match self.active_side {
            PanelSide::Local => "Local",
            PanelSide::Remote => "Remote",
        };
        self.last_status = Some(StatusMessage::info(format!("Panel: {label}")));
    }

    /// Enter the selected directory on the active panel. Returns the panel
    /// side and new path so the App can start a load.
    pub fn enter_selected(&mut self) -> Option<(PanelSide, String)> {
        let side = self.active_side;
        let item = self.panel(side).selected_item()?.clone();
        if !item.is_directory {
            return None;
        }
        let state = self.panel(side);
        let new_path = match side {
            PanelSide::Local => resolve_local_path(&state.current_path, &item.name),
            PanelSide::Remote => resolve_remote_path(&state.current_path, &item.name),
        };
        self.last_status = Some(StatusMessage::info(format!("Entering {new_path}...")));
        Some((side, new_path))
    }

    /// Go to the parent directory on the active panel.
    pub fn go_parent(&mut self) -> Option<(PanelSide, String)> {
        let side = self.active_side;
        let state = self.panel(side);
        let new_path = match side {
            PanelSide::Local => {
                let current = state.current_path.clone();
                let trimmed = current.trim_end_matches(['/', '\\']);
                let path = Path::new(trimmed);
                let parent = path.parent()?;
                let parent_str = parent.to_string_lossy().to_string();
                if parent_str == current || parent_str == trimmed {
                    return None;
                }
                if parent_str.is_empty() {
                    return None;
                }
                parent_str
            }
            PanelSide::Remote => remote_parent_path(&state.current_path)?,
        };
        self.last_status = Some(StatusMessage::info(format!("Going to {new_path}...")));
        Some((side, new_path))
    }

    // ------------------------------------------------------------------
    // Command line editing
    // ------------------------------------------------------------------

    fn char_to_byte(value: &str, char_index: usize) -> usize {
        value
            .char_indices()
            .nth(char_index)
            .map(|(idx, _)| idx)
            .unwrap_or(value.len())
    }

    fn cmd_char_len(&self) -> usize {
        self.cmd_buffer.chars().count()
    }

    fn cmd_sync_cursor(&mut self) {
        let len = self.cmd_char_len();
        if self.cmd_cursor > len {
            self.cmd_cursor = len;
        }
    }

    fn cmd_set_status(&mut self) {
        self.last_status = Some(StatusMessage::info(format!("> {}_", self.cmd_buffer)));
    }

    fn cmd_edit_changed(&mut self) {
        self.pending_completion = None;
        self.cmd_sync_cursor();
        self.cmd_set_status();
    }

    pub fn enter_command_mode(&mut self, initial: Option<&str>) {
        self.cmd_mode = true;
        self.cmd_buffer = initial.unwrap_or("").to_string();
        self.cmd_cursor = self.cmd_buffer.chars().count();
        self.cmd_history_idx = self.cmd_history.len();
        self.pending_completion = None;
        self.cmd_set_status();
    }

    pub fn exit_command_mode(&mut self) {
        self.cmd_mode = false;
        self.cmd_buffer.clear();
        self.cmd_cursor = 0;
        self.pending_completion = None;
        self.last_status = Some(StatusMessage::info("Ready"));
    }

    pub fn cmd_insert_text(&mut self, text: &str) {
        if !self.cmd_mode || text.is_empty() {
            return;
        }
        self.cmd_sync_cursor();
        let byte = Self::char_to_byte(&self.cmd_buffer, self.cmd_cursor);
        self.cmd_buffer.insert_str(byte, text);
        self.cmd_cursor += text.chars().count();
        self.cmd_edit_changed();
    }

    pub fn cmd_backspace(&mut self) {
        if !self.cmd_mode {
            return;
        }
        self.cmd_sync_cursor();
        if self.cmd_cursor == 0 {
            return;
        }
        let start = Self::char_to_byte(&self.cmd_buffer, self.cmd_cursor - 1);
        let end = Self::char_to_byte(&self.cmd_buffer, self.cmd_cursor);
        self.cmd_buffer.replace_range(start..end, "");
        self.cmd_cursor -= 1;
        self.cmd_edit_changed();
    }

    pub fn cmd_left(&mut self) {
        self.cmd_sync_cursor();
        self.cmd_cursor = self.cmd_cursor.saturating_sub(1);
        self.pending_completion = None;
    }

    pub fn cmd_right(&mut self) {
        self.cmd_sync_cursor();
        let len = self.cmd_char_len();
        self.cmd_cursor = (self.cmd_cursor + 1).min(len);
        self.pending_completion = None;
    }

    pub fn cmd_home(&mut self) {
        self.cmd_cursor = 0;
        self.pending_completion = None;
    }

    pub fn cmd_end(&mut self) {
        self.cmd_cursor = self.cmd_char_len();
        self.pending_completion = None;
    }

    pub fn cmd_history_prev(&mut self) {
        if !self.cmd_mode || self.cmd_history.is_empty() {
            return;
        }
        if self.cmd_history_idx == 0 {
            return;
        }
        if self.cmd_history_idx > self.cmd_history.len() {
            self.cmd_history_idx = self.cmd_history.len();
        }
        self.cmd_history_idx -= 1;
        self.cmd_buffer = self.cmd_history[self.cmd_history_idx].clone();
        self.cmd_cursor = self.cmd_buffer.chars().count();
        self.pending_completion = None;
        self.cmd_set_status();
    }

    pub fn cmd_history_next(&mut self) {
        if !self.cmd_mode {
            return;
        }
        if self.cmd_history_idx + 1 < self.cmd_history.len() {
            self.cmd_history_idx += 1;
            self.cmd_buffer = self.cmd_history[self.cmd_history_idx].clone();
        } else {
            self.cmd_history_idx = self.cmd_history.len();
            self.cmd_buffer.clear();
        }
        self.cmd_cursor = self.cmd_buffer.chars().count();
        self.pending_completion = None;
        self.cmd_set_status();
    }

    fn push_history(&mut self, command: &str) {
        self.cmd_history.push(command.to_string());
        if self.cmd_history.len() > CMD_HISTORY_LIMIT {
            let overflow = self.cmd_history.len() - CMD_HISTORY_LIMIT;
            self.cmd_history.drain(0..overflow);
        }
        self.cmd_history_idx = self.cmd_history.len();
    }

    /// Take the trimmed command for execution, clear the input buffer and
    /// record it in history. Command mode stays active. Returns `None` for an
    /// empty input.
    pub fn take_command_to_execute(&mut self) -> Option<String> {
        if !self.cmd_mode {
            return None;
        }
        let command = self.cmd_buffer.trim().to_string();
        self.cmd_buffer.clear();
        self.cmd_cursor = 0;
        self.pending_completion = None;
        if command.is_empty() {
            return None;
        }
        self.push_history(&command);
        Some(command)
    }

    pub fn prefill_upload(&mut self) -> bool {
        let item = self.local.selected_item().cloned();
        match item {
            Some(item) if !item.is_directory => {
                let local_path = resolve_local_path(&self.local.current_path, &item.name);
                let remote_path = resolve_remote_path(&self.remote.current_path, &item.name);
                self.enter_command_mode(Some(&format!("upload {local_path} {remote_path}")));
                true
            }
            _ => {
                self.last_status =
                    Some(StatusMessage::warning("Select a file in Local panel first"));
                false
            }
        }
    }

    pub fn prefill_download(&mut self) -> bool {
        let item = self.remote.selected_item().cloned();
        match item {
            Some(item) if !item.is_directory => {
                let remote_path = resolve_remote_path(&self.remote.current_path, &item.name);
                let local_path = resolve_local_path(&self.local.current_path, &item.name);
                self.enter_command_mode(Some(&format!("download {remote_path} {local_path}")));
                true
            }
            _ => {
                self.last_status = Some(StatusMessage::warning(
                    "Select a file in Remote panel first",
                ));
                false
            }
        }
    }

    // ------------------------------------------------------------------
    // Tab completion
    // ------------------------------------------------------------------

    /// Split text before the cursor the same way JS `split(/\s+/)` does,
    /// including leading/trailing empty tokens.
    fn split_before_tokens(before: &str) -> Vec<String> {
        if before.is_empty() {
            return vec![String::new()];
        }
        let mut parts: Vec<String> = Vec::new();
        let chars: Vec<char> = before.chars().collect();
        let mut i = 0usize;
        let mut current = String::new();
        let starts_ws = chars.first().is_some_and(|c| c.is_whitespace());
        if starts_ws {
            parts.push(String::new());
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
        }
        while i < chars.len() {
            let ch = chars[i];
            if ch.is_whitespace() {
                parts.push(std::mem::take(&mut current));
                while i < chars.len() && chars[i].is_whitespace() {
                    i += 1;
                }
                if i == chars.len() {
                    parts.push(String::new());
                }
            } else {
                current.push(ch);
                i += 1;
            }
        }
        if !before.chars().last().is_some_and(char::is_whitespace) {
            parts.push(current);
        }
        parts
    }

    fn before_and_after(&self) -> (String, String) {
        let cursor = self.cmd_cursor.min(self.cmd_char_len());
        let before: String = self.cmd_buffer.chars().take(cursor).collect();
        let after: String = self.cmd_buffer.chars().skip(cursor).collect();
        (before, after)
    }

    fn completion_side(&self, command: &str, arg_index: usize) -> PanelSide {
        match (command, arg_index) {
            ("upload", 0) => PanelSide::Local,
            ("upload", 1) => PanelSide::Remote,
            ("download", 0) => PanelSide::Remote,
            ("download", 1) => PanelSide::Local,
            _ => self.active_side,
        }
    }

    /// Start Tab completion. Command names complete synchronously; path
    /// arguments produce a `CompletionRequest` for the App/backend to list.
    pub fn start_completion(&mut self) -> CompletionStart {
        if !self.cmd_mode {
            return CompletionStart::Handled;
        }
        self.pending_completion = None;
        let (before, after) = self.before_and_after();
        let mut parts = Self::split_before_tokens(&before);
        let current_token = parts.last().cloned().unwrap_or_default();

        if parts.len() <= 1 {
            let matches = complete_command_name(&current_token);
            if matches.len() == 1 {
                if let Some(last) = parts.last_mut() {
                    *last = matches[0].to_string();
                }
                self.cmd_buffer = format!("{} {}", parts.join(" "), after);
                self.cmd_cursor = self.cmd_buffer.chars().count() - after.chars().count();
            } else if matches.len() > 1 {
                self.last_status = Some(StatusMessage::info(format!(
                    "Candidates: {}",
                    matches.join(", ")
                )));
                return CompletionStart::Handled;
            }
            self.cmd_sync_cursor();
            self.cmd_set_status();
            return CompletionStart::Handled;
        }

        let command = parts[0].clone();
        let arg_index = parts.len().saturating_sub(2);
        let side = self.completion_side(&command, arg_index);
        let current_path = self.panel(side).current_path.clone();
        let scope: CompletionScope = resolve_completion_scope(side, &current_path, &current_token);
        self.completion_seq = self.completion_seq.wrapping_add(1);
        let request = CompletionRequest {
            id: self.completion_seq,
            side,
            directory: scope.directory,
            prefix: scope.prefix,
            token_prefix: scope.token_prefix,
            parts,
            after,
        };
        self.pending_completion = Some(request.clone());
        CompletionStart::Path(request)
    }

    /// Apply backend candidates to the pending completion request. Returns
    /// true when the result belonged to the pending request (even if no
    /// candidate matched) and was consumed.
    pub fn apply_completion(
        &mut self,
        request_id: u64,
        result: Result<Vec<CompletionCandidate>, String>,
    ) -> bool {
        let Some(request) = self.pending_completion.take() else {
            return false;
        };
        if request.id != request_id {
            return false;
        }
        let Ok(candidates) = result else {
            self.cmd_set_status();
            return true;
        };
        let matches: Vec<CompletionCandidate> = candidates
            .into_iter()
            .filter(|candidate| candidate.name.starts_with(&request.prefix))
            .collect();
        if matches.is_empty() {
            self.cmd_set_status();
            return true;
        }
        if matches.len() == 1 {
            let candidate = &matches[0];
            let sep = match request.side {
                PanelSide::Local => std::path::MAIN_SEPARATOR,
                PanelSide::Remote => '/',
            };
            let suffix = if candidate.is_directory {
                sep.to_string()
            } else {
                " ".to_string()
            };
            let completed = format!("{}{}{}", request.token_prefix, candidate.name, suffix);
            let mut parts = request.parts.clone();
            if let Some(last) = parts.last_mut() {
                *last = completed;
            }
            self.cmd_buffer = format!("{}{}", parts.join(" "), request.after);
            self.cmd_cursor = self.cmd_buffer.chars().count() - request.after.chars().count();
            self.cmd_sync_cursor();
            self.cmd_set_status();
            return true;
        }

        let names: Vec<String> = matches.iter().map(|c| c.name.clone()).collect();
        let common = common_prefix(&names);
        if common.chars().count() > request.prefix.chars().count() {
            let mut parts = request.parts.clone();
            if let Some(last) = parts.last_mut() {
                *last = format!("{}{}", request.token_prefix, common);
            }
            self.cmd_buffer = format!("{}{}", parts.join(" "), request.after);
            self.cmd_cursor = self.cmd_buffer.chars().count() - request.after.chars().count();
            self.cmd_sync_cursor();
        }
        let preview: Vec<String> = matches
            .iter()
            .take(8)
            .map(|m| {
                if m.is_directory {
                    format!("{}/", m.name)
                } else {
                    m.name.clone()
                }
            })
            .collect();
        let more = if matches.len() > 8 { "  ..." } else { "" };
        self.last_status = Some(StatusMessage::info(format!(
            "Candidates: {}{}",
            preview.join("  "),
            more
        )));
        true
    }

    // ------------------------------------------------------------------
    // Transfers
    // ------------------------------------------------------------------

    pub fn begin_transfer(
        &mut self,
        direction: TransferDirection,
        file_name: &str,
    ) -> Option<(u64, CancellationToken)> {
        if self.transfer.is_some() {
            self.last_status = Some(StatusMessage::warning(
                "Another transfer is running — press Esc to cancel it",
            ));
            return None;
        }
        let id = self.next_transfer_id;
        self.next_transfer_id = self.next_transfer_id.wrapping_add(1);
        let cancel = CancellationToken::new();
        let label = match direction {
            TransferDirection::Upload => format!("Uploading {file_name}"),
            TransferDirection::Download => format!("Downloading {file_name}"),
        };
        self.transfer = Some(TransferState {
            id,
            cancel: cancel.clone(),
            direction,
            label,
            file_name: file_name.to_string(),
            transferred: 0,
            total: 0,
        });
        Some((id, cancel))
    }

    pub fn update_transfer_progress(&mut self, id: u64, transferred: u64, total: u64) -> bool {
        match self.transfer.as_mut() {
            Some(transfer) if transfer.id == id => {
                transfer.transferred = transferred;
                transfer.total = total;
                true
            }
            _ => false,
        }
    }

    pub fn finish_transfer(&mut self, id: u64) -> bool {
        if self.transfer.as_ref().is_some_and(|t| t.id == id) {
            self.transfer = None;
            true
        } else {
            false
        }
    }

    /// Cancel the running transfer. Returns true when one was cancelled.
    pub fn cancel_transfer(&mut self) -> bool {
        if let Some(transfer) = &self.transfer {
            transfer.cancel.cancel();
            self.last_status = Some(StatusMessage::warning("Cancelling transfer..."));
            true
        } else {
            false
        }
    }

    pub fn is_transferring(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn helper_line(&self) -> &'static str {
        if self.transfer.is_some() {
            HELP_LINE_TRANSFER
        } else {
            HELP_LINE_DEFAULT
        }
    }

    /// Apply a completed command outcome: final status, clearing transfer
    /// state. Reload targets are returned to the App.
    pub fn apply_command_outcome(&mut self, outcome: &CommandOutcome) {
        self.last_status = Some(outcome.status.clone());
        if outcome.transfer_finished {
            if let Some(id) = outcome.transfer_id {
                self.finish_transfer(id);
            }
        }
    }

    pub fn destroy(&mut self) {
        self.destroyed = true;
        self.local_token = self.local_token.wrapping_add(1);
        self.remote_token = self.remote_token.wrapping_add(1);
        if let Some(transfer) = &self.transfer {
            transfer.cancel.cancel();
        }
        self.pending_completion = None;
    }
}

// ---------------------------------------------------------------------------
// Command planning
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SftpPlan {
    Upload {
        local_path: String,
        remote_path: String,
        raw_dest: Option<String>,
        file_name: String,
    },
    Download {
        remote_path: String,
        local_path: String,
        raw_dest: Option<String>,
        file_name: String,
    },
    Mkdir {
        side: PanelSide,
        target: String,
        display_name: String,
    },
    Delete {
        side: PanelSide,
        path: String,
        name: String,
        is_dir_hint: Option<bool>,
    },
    Move {
        side: PanelSide,
        old_path: String,
        old_name: String,
        new_path: String,
        dst_trailing: bool,
    },
    ChangeDir {
        side: PanelSide,
        target: String,
    },
    Refresh,
    Hidden {
        show: bool,
    },
    Status {
        status: StatusMessage,
    },
}

fn status_plan(text: &str, kind: StatusKind) -> SftpPlan {
    SftpPlan::Status {
        status: StatusMessage::new(text, kind),
    }
}

fn expand_remote_arg(value: &str, state: &SftpState) -> String {
    if value == "~" || value.starts_with("~/") {
        expand_remote_tilde(value, state.remote_home.as_deref().unwrap_or(""))
    } else {
        value.to_string()
    }
}

fn expand_active_arg(value: &str, side: PanelSide, local_home: &str, state: &SftpState) -> String {
    match side {
        PanelSide::Local => expand_local_tilde(value, local_home),
        PanelSide::Remote => expand_remote_arg(value, state),
    }
}

/// Turn an input command line into an executable plan (pure). Usage errors,
/// unknown commands and empty selections become `SftpPlan::Status`.
pub fn plan_command(state: &SftpState, input: &str, local_home: &str) -> SftpPlan {
    let parsed = parse_command(input);
    let cmd = parsed.command.as_str();
    let args = &parsed.args;
    let active = state.active_side;
    let local_cwd = state.local.current_path.as_str();
    let remote_cwd = state.remote.current_path.as_str();

    match cmd {
        "upload" => {
            if args.is_empty() {
                return status_plan(
                    "Usage: upload <local_path> [remote_path]",
                    StatusKind::Error,
                );
            }
            let source = expand_local_tilde(&args[0], local_home);
            let raw_dest = args.get(1).map(|d| expand_remote_arg(d, state));
            let target = resolve_upload_target(remote_cwd, &source, raw_dest.as_deref());
            let local_path = if is_absolute_local_path(&target.local_path) {
                target.local_path.clone()
            } else {
                resolve_local_path(local_cwd, &target.local_path)
            };
            SftpPlan::Upload {
                local_path,
                remote_path: target.remote_path,
                raw_dest,
                file_name: target.file_name,
            }
        }
        "download" => {
            if args.is_empty() {
                return status_plan(
                    "Usage: download <remote_path> [local_path]",
                    StatusKind::Error,
                );
            }
            let raw_source = expand_remote_arg(&args[0], state);
            let source = resolve_remote_path(remote_cwd, &raw_source);
            let raw_dest = args.get(1).map(|d| expand_local_tilde(d, local_home));
            let target = resolve_download_target(local_cwd, &source, raw_dest.as_deref());
            SftpPlan::Download {
                remote_path: target.remote_path,
                local_path: target.local_path,
                raw_dest,
                file_name: target.file_name,
            }
        }
        "mkdir" => {
            if args.is_empty() {
                return status_plan("Usage: mkdir <name>", StatusKind::Error);
            }
            let name = expand_active_arg(&args[0], active, local_home, state);
            let target = resolve_mkdir_target(active, local_cwd, remote_cwd, &name);
            SftpPlan::Mkdir {
                side: active,
                target,
                display_name: name,
            }
        }
        "rm" => {
            if args.len() > 1 {
                return status_plan("Usage: rm [path]", StatusKind::Error);
            }
            if args.is_empty() {
                let Some(item) = state.panel(active).selected_item().cloned() else {
                    return status_plan("Nothing selected", StatusKind::Error);
                };
                let path = resolve_command_path(active, local_cwd, remote_cwd, &item.name);
                SftpPlan::Delete {
                    side: active,
                    path,
                    name: item.name,
                    is_dir_hint: Some(item.is_directory),
                }
            } else {
                let raw = expand_active_arg(&args[0], active, local_home, state);
                let path = resolve_command_path(active, local_cwd, remote_cwd, &raw);
                let name = path_display_name(active, &path);
                SftpPlan::Delete {
                    side: active,
                    path,
                    name,
                    is_dir_hint: None,
                }
            }
        }
        "mv" => {
            if args.len() != 2 {
                return status_plan("Usage: mv <src> <dst>", StatusKind::Error);
            }
            let src_arg = expand_active_arg(&args[0], active, local_home, state);
            let dst_arg = expand_active_arg(&args[1], active, local_home, state);
            let old_path = resolve_command_path(active, local_cwd, remote_cwd, &src_arg);
            let new_path = resolve_command_path(active, local_cwd, remote_cwd, &dst_arg);
            SftpPlan::Move {
                side: active,
                old_name: path_display_name(active, &old_path),
                old_path,
                new_path,
                dst_trailing: has_trailing_separator(&dst_arg),
            }
        }
        "cd" => {
            if args.is_empty() {
                return status_plan("Usage: cd <path>", StatusKind::Error);
            }
            let expanded = expand_active_arg(&args[0], active, local_home, state);
            let target = match active {
                PanelSide::Local => resolve_local_path(local_cwd, &expanded),
                PanelSide::Remote => resolve_remote_path(remote_cwd, &expanded),
            };
            SftpPlan::ChangeDir {
                side: active,
                target,
            }
        }
        "refresh" => SftpPlan::Refresh,
        "hidden" => {
            let show = args.first().map(String::as_str) != Some("off");
            SftpPlan::Hidden { show }
        }
        other => status_plan(&format!("Unknown command: {other}"), StatusKind::Error),
    }
}

// ---------------------------------------------------------------------------
// Async command executor
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadTarget {
    pub side: PanelSide,
    /// `None` reloads the panel's current path; `Some(path)` changes to it.
    pub path: Option<String>,
}

impl ReloadTarget {
    pub fn current(side: PanelSide) -> Self {
        Self { side, path: None }
    }
    pub fn at(side: PanelSide, path: impl Into<String>) -> Self {
        Self {
            side,
            path: Some(path.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    pub ok: bool,
    pub status: StatusMessage,
    pub reloads: Vec<ReloadTarget>,
    pub transfer_finished: bool,
    pub transfer_id: Option<u64>,
}

impl CommandOutcome {
    fn plain(ok: bool, status: StatusMessage, reloads: Vec<ReloadTarget>) -> Self {
        Self {
            ok,
            status,
            reloads,
            transfer_finished: false,
            transfer_id: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExecContext {
    pub active_side: PanelSide,
    pub local_cwd: String,
    pub remote_cwd: String,
    pub local_home: String,
    pub remote_home: Option<String>,
    pub cancel: CancellationToken,
    /// Set for upload/download plans so the App can clear the right transfer.
    pub transfer_id: Option<u64>,
}

pub type ProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;
pub type ConfirmCallback =
    Arc<dyn Fn(ConfirmRequest) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

fn transfer_outcome(
    ok: bool,
    status: StatusMessage,
    reloads: Vec<ReloadTarget>,
    transfer_id: Option<u64>,
) -> CommandOutcome {
    CommandOutcome {
        ok,
        status,
        reloads,
        transfer_finished: true,
        transfer_id,
    }
}

async fn is_local_dir(path: &str) -> Result<bool, String> {
    match tokio::fs::metadata(path).await {
        Ok(meta) => Ok(meta.is_dir()),
        Err(err) => Err(err.to_string()),
    }
}

async fn is_remote_dir(client: &SftpClient, path: &str) -> Result<bool, String> {
    client.stat(path).await.map(|meta| meta.is_dir)
}

/// Execute a planned command against the backend. Transfer progress is
/// reported through `progress`, and `rm` asks `confirm` before deleting.
pub async fn execute_plan(
    plan: SftpPlan,
    client: &SftpClient,
    ctx: &ExecContext,
    progress: ProgressCallback,
    confirm: ConfirmCallback,
) -> CommandOutcome {
    match plan {
        SftpPlan::Status { status } => CommandOutcome::plain(false, status, Vec::new()),
        SftpPlan::Upload {
            local_path,
            mut remote_path,
            raw_dest,
            file_name,
        } => {
            if let Some(dest) = raw_dest.as_deref() {
                if !has_trailing_separator(dest) {
                    if let Ok(meta) = client.stat(&remote_path).await {
                        if meta.is_dir {
                            remote_path = resolve_remote_path(&remote_path, &file_name);
                        }
                    }
                }
            }
            let on_progress = {
                let progress = progress.clone();
                move |transferred: u64, total: u64| progress(transferred, total)
            };
            match client
                .upload(
                    Path::new(&local_path),
                    &remote_path,
                    &ctx.cancel,
                    &on_progress,
                )
                .await
            {
                Ok(()) => transfer_outcome(
                    true,
                    StatusMessage::success(format!("Uploaded: {file_name}")),
                    vec![ReloadTarget::current(PanelSide::Remote)],
                    ctx.transfer_id,
                ),
                Err(err) if is_transfer_cancelled(&err) => transfer_outcome(
                    false,
                    StatusMessage::warning(format!("Upload cancelled: {file_name}")),
                    vec![ReloadTarget::current(PanelSide::Remote)],
                    ctx.transfer_id,
                ),
                Err(err) => {
                    log_error(
                        "sftp-tab",
                        &format!("[SFTP UPLOAD] {local_path} → {remote_path}: {err}"),
                    );
                    transfer_outcome(
                        false,
                        StatusMessage::error(format!("Upload failed: {err}")),
                        Vec::new(),
                        ctx.transfer_id,
                    )
                }
            }
        }
        SftpPlan::Download {
            remote_path,
            mut local_path,
            raw_dest,
            file_name,
        } => {
            if let Some(dest) = raw_dest.as_deref() {
                if !has_trailing_separator(dest) && is_local_dir(&local_path).await.unwrap_or(false)
                {
                    local_path = resolve_local_path(&local_path, &file_name);
                }
            }
            let on_progress = {
                let progress = progress.clone();
                move |transferred: u64, total: u64| progress(transferred, total)
            };
            match client
                .download(
                    &remote_path,
                    Path::new(&local_path),
                    &ctx.cancel,
                    &on_progress,
                )
                .await
            {
                Ok(()) => transfer_outcome(
                    true,
                    StatusMessage::success(format!("Downloaded: {file_name}")),
                    vec![ReloadTarget::current(PanelSide::Local)],
                    ctx.transfer_id,
                ),
                Err(err) if is_transfer_cancelled(&err) => transfer_outcome(
                    false,
                    StatusMessage::warning(format!("Download cancelled: {file_name}")),
                    vec![ReloadTarget::current(PanelSide::Local)],
                    ctx.transfer_id,
                ),
                Err(err) => {
                    log_error(
                        "sftp-tab",
                        &format!("[SFTP DOWNLOAD] {remote_path} → {local_path}: {err}"),
                    );
                    transfer_outcome(
                        false,
                        StatusMessage::error(format!("Download failed: {err}")),
                        Vec::new(),
                        ctx.transfer_id,
                    )
                }
            }
        }
        SftpPlan::Mkdir {
            side,
            target,
            display_name,
        } => {
            let result = match side {
                PanelSide::Remote => client.mkdir(&target).await,
                PanelSide::Local => tokio::fs::create_dir(&target)
                    .await
                    .map_err(|e| e.to_string()),
            };
            match result {
                Ok(()) => CommandOutcome::plain(
                    true,
                    StatusMessage::success(format!("Created: {display_name}")),
                    vec![ReloadTarget::current(side)],
                ),
                Err(message) => {
                    log_error("sftp-tab", &format!("[SFTP MKDIR] {target}: {message}"));
                    CommandOutcome::plain(
                        false,
                        StatusMessage::error(format!("Mkdir failed: {message}")),
                        Vec::new(),
                    )
                }
            }
        }
        SftpPlan::Delete {
            side,
            path,
            name,
            is_dir_hint,
        } => {
            let is_dir = match is_dir_hint {
                Some(hint) => hint,
                None => {
                    let result = match side {
                        PanelSide::Remote => is_remote_dir(client, &path).await,
                        PanelSide::Local => is_local_dir(&path).await,
                    };
                    match result {
                        Ok(dir) => dir,
                        Err(message) => {
                            log_error("sftp-tab", &format!("[SFTP RM] {path}: {message}"));
                            return CommandOutcome::plain(
                                false,
                                StatusMessage::error(format!("rm failed: {message}")),
                                Vec::new(),
                            );
                        }
                    }
                }
            };
            let title = match side {
                PanelSide::Remote => "Delete remote item",
                PanelSide::Local => "Delete local item",
            };
            let kind = if is_dir { "directory" } else { "file" };
            let extra = if is_dir {
                " The directory must be empty."
            } else {
                ""
            };
            let request = ConfirmRequest::new(
                title,
                format!("Delete {kind} \"{name}\"?{extra} This cannot be undone."),
            )
            .confirm_label("Delete")
            .danger(true);
            if !confirm(request).await {
                return CommandOutcome::plain(
                    false,
                    StatusMessage::warning("Delete cancelled"),
                    Vec::new(),
                );
            }
            let result = match (side, is_dir) {
                (PanelSide::Remote, true) => client.rmdir(&path).await,
                (PanelSide::Remote, false) => client.unlink(&path).await,
                (PanelSide::Local, true) => tokio::fs::remove_dir(&path)
                    .await
                    .map_err(|e| e.to_string()),
                (PanelSide::Local, false) => tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| e.to_string()),
            };
            match result {
                Ok(()) => CommandOutcome::plain(
                    true,
                    StatusMessage::success(format!("Deleted: {name}")),
                    vec![ReloadTarget::current(side)],
                ),
                Err(message) => {
                    log_error("sftp-tab", &format!("[SFTP RM] {path}: {message}"));
                    CommandOutcome::plain(
                        false,
                        StatusMessage::error(format!("rm failed: {message}")),
                        Vec::new(),
                    )
                }
            }
        }
        SftpPlan::Move {
            side,
            old_path,
            old_name,
            mut new_path,
            dst_trailing,
        } => {
            let dst_is_dir = if dst_trailing {
                true
            } else {
                match side {
                    PanelSide::Remote => is_remote_dir(client, &new_path).await.unwrap_or(false),
                    PanelSide::Local => is_local_dir(&new_path).await.unwrap_or(false),
                }
            };
            if dst_is_dir {
                new_path = match side {
                    PanelSide::Local => resolve_local_path(&new_path, &old_name),
                    PanelSide::Remote => resolve_remote_path(&new_path, &old_name),
                };
            }
            if old_path == new_path {
                return CommandOutcome::plain(
                    false,
                    StatusMessage::error("Source and destination are the same"),
                    Vec::new(),
                );
            }
            if is_same_or_descendant_path(side, &old_path, &new_path) {
                return CommandOutcome::plain(
                    false,
                    StatusMessage::error("Cannot move a directory into itself"),
                    Vec::new(),
                );
            }
            let result = match side {
                PanelSide::Remote => client.rename(&old_path, &new_path).await,
                PanelSide::Local => tokio::fs::rename(&old_path, &new_path)
                    .await
                    .map_err(|e| e.to_string()),
            };
            match result {
                Ok(()) => {
                    let new_name = path_display_name(side, &new_path);
                    CommandOutcome::plain(
                        true,
                        StatusMessage::success(format!("Moved: {old_name} → {new_name}")),
                        vec![ReloadTarget::current(side)],
                    )
                }
                Err(message) => {
                    log_error(
                        "sftp-tab",
                        &format!("[SFTP MV] {old_path} → {new_path}: {message}"),
                    );
                    CommandOutcome::plain(
                        false,
                        StatusMessage::error(format!("mv failed: {message}")),
                        Vec::new(),
                    )
                }
            }
        }
        SftpPlan::ChangeDir { side, target } => {
            let check = match side {
                PanelSide::Remote => client.stat(&target).await.map(|m| m.is_dir),
                PanelSide::Local => is_local_dir(&target).await,
            };
            match check {
                Ok(true) => {
                    let other = match side {
                        PanelSide::Local => ReloadTarget::current(PanelSide::Remote),
                        PanelSide::Remote => ReloadTarget::current(PanelSide::Local),
                    };
                    CommandOutcome::plain(
                        true,
                        StatusMessage::success(format!("Changed to: {target}")),
                        vec![ReloadTarget::at(side, target), other],
                    )
                }
                Ok(false) => CommandOutcome::plain(
                    false,
                    StatusMessage::error("cd failed: Not a directory"),
                    Vec::new(),
                ),
                Err(message) => CommandOutcome::plain(
                    false,
                    StatusMessage::error(format!("cd failed: {message}")),
                    Vec::new(),
                ),
            }
        }
        SftpPlan::Refresh => CommandOutcome::plain(
            true,
            StatusMessage::success("Refreshed"),
            vec![
                ReloadTarget::current(PanelSide::Local),
                ReloadTarget::current(PanelSide::Remote),
            ],
        ),
        SftpPlan::Hidden { show } => {
            let text = if show {
                "System files: shown"
            } else {
                "System files: hidden"
            };
            CommandOutcome::plain(
                true,
                StatusMessage::new(text, StatusKind::Warning),
                vec![ReloadTarget::current(PanelSide::Local)],
            )
        }
    }
}

/// Helper used by tests and the App when creating an `ExecContext`.
pub fn exec_context_for_state(
    state: &SftpState,
    local_home: impl Into<String>,
    cancel: CancellationToken,
) -> ExecContext {
    ExecContext {
        active_side: state.active_side,
        local_cwd: state.local.current_path.clone(),
        remote_cwd: state.remote.current_path.clone(),
        local_home: local_home.into(),
        remote_home: state.remote_home.clone(),
        cancel,
        transfer_id: state.transfer.as_ref().map(|t| t.id),
    }
}
