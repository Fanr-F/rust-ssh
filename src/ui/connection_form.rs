//! Add/edit connection form: pure input buffers, validation and rendering.
//!
//! Field indices reported to the keymap context:
//! 0 Name, 1 Host, 2 Port, 3 Username, 4 Auth, 5 Key Path / Password /
//! Passphrase (credential area), 6 Save, 7 Cancel, 8 Delete.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

use super::form_model::{build_connection_config, create_form_state, validate_form, FormState};
use super::password_field::{
    apply_password_key, apply_password_paste, PasswordEdit, PasswordKeyInput,
};
use super::text::truncate_display;
use super::theme;
use crate::keymap::NormalizedKey;
use crate::types::{AuthType, ConnectionConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormFocus {
    Name,
    Host,
    Port,
    Username,
    Auth,
    KeyPath,
    Password,
    Passphrase,
    Save,
    Cancel,
    Delete,
}

impl FormFocus {
    /// Logical field index exposed to keymap `when` predicates.
    pub fn form_field_index(self) -> i32 {
        match self {
            FormFocus::Name => 0,
            FormFocus::Host => 1,
            FormFocus::Port => 2,
            FormFocus::Username => 3,
            FormFocus::Auth => 4,
            FormFocus::KeyPath | FormFocus::Password | FormFocus::Passphrase => 5,
            FormFocus::Save => 6,
            FormFocus::Cancel => 7,
            FormFocus::Delete => 8,
        }
    }

    fn next(self, auth: AuthType, has_existing: bool) -> FormFocus {
        use FormFocus::*;
        match self {
            Name => Host,
            Host => Port,
            Port => Username,
            Username => Auth,
            Auth => match auth {
                AuthType::Key => KeyPath,
                AuthType::Password => Password,
            },
            KeyPath => Passphrase,
            Passphrase => Save,
            Password => Save,
            Save => Cancel,
            Cancel => {
                if has_existing {
                    Delete
                } else {
                    Name
                }
            }
            Delete => Name,
        }
    }

    fn previous(self, auth: AuthType, has_existing: bool) -> FormFocus {
        use FormFocus::*;
        match self {
            Name => {
                if has_existing {
                    Delete
                } else {
                    Cancel
                }
            }
            Host => Name,
            Port => Host,
            Username => Port,
            Auth => Username,
            KeyPath => Auth,
            Password => Auth,
            Passphrase => KeyPath,
            Save => match auth {
                AuthType::Key => Passphrase,
                AuthType::Password => Password,
            },
            Cancel => Save,
            Delete => Cancel,
        }
    }

    pub fn is_secret(self) -> bool {
        matches!(self, FormFocus::Password | FormFocus::Passphrase)
    }

    pub fn is_editable_input(self) -> bool {
        self.is_text_input() || self.is_secret()
    }

    pub fn is_text_input(self) -> bool {
        matches!(
            self,
            FormFocus::Name
                | FormFocus::Host
                | FormFocus::Port
                | FormFocus::Username
                | FormFocus::KeyPath
        )
    }
}

/// Single-line editable text buffer with cursor and optional selection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextInput {
    pub chars: Vec<char>,
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl TextInput {
    pub fn new(value: &str) -> Self {
        let chars: Vec<char> = value.chars().collect();
        let cursor = chars.len();
        Self {
            chars,
            cursor,
            anchor: None,
        }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn select_all(&mut self) {
        self.cursor = self.chars.len();
        self.anchor = Some(0);
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let cursor = self.cursor.min(self.chars.len());
        let anchor = anchor.min(self.chars.len());
        if anchor == cursor {
            None
        } else {
            Some((anchor.min(cursor), anchor.max(cursor)))
        }
    }

    pub fn set_cursor(&mut self, cursor: usize) {
        self.cursor = cursor.min(self.chars.len());
        self.anchor = None;
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((start, end)) = self.selection() {
            self.chars.drain(start..end);
            self.cursor = start;
            self.anchor = None;
            true
        } else {
            false
        }
    }

    pub fn insert_str(&mut self, text: &str) {
        self.delete_selection();
        let insert: Vec<char> = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        if insert.is_empty() {
            return;
        }
        let cursor = self.cursor.min(self.chars.len());
        let count = insert.len();
        self.chars.splice(cursor..cursor, insert);
        self.cursor = cursor + count;
        self.anchor = None;
    }

    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor > 0 && self.cursor <= self.chars.len() {
            self.chars.remove(self.cursor - 1);
            self.cursor -= 1;
        }
        self.anchor = None;
    }

    pub fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
        self.anchor = None;
    }

    pub fn move_left(&mut self, shift: bool) {
        if shift {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
            self.cursor = self.cursor.saturating_sub(1);
        } else {
            self.cursor = self
                .selection()
                .map(|(s, _)| s)
                .unwrap_or(self.cursor.saturating_sub(1));
            self.anchor = None;
        }
    }

    pub fn move_right(&mut self, shift: bool) {
        if shift {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
            self.cursor = (self.cursor + 1).min(self.chars.len());
        } else {
            self.cursor = self
                .selection()
                .map(|(_, e)| e)
                .unwrap_or((self.cursor + 1).min(self.chars.len()));
            self.anchor = None;
        }
    }

    pub fn move_home(&mut self, shift: bool) {
        if shift && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = 0;
        if !shift {
            self.anchor = None;
        }
    }

    pub fn move_end(&mut self, shift: bool) {
        if shift && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = self.chars.len();
        if !shift {
            self.anchor = None;
        }
    }

    /// Apply a normalized key that was not consumed by the keymap.
    pub fn apply_key(&mut self, key: &NormalizedKey) {
        if key.ctrl && key.name == "a" {
            self.select_all();
            return;
        }
        match key.name.as_str() {
            "backspace" => self.backspace(),
            "delete" => self.delete_forward(),
            "left" => self.move_left(key.shift),
            "right" => self.move_right(key.shift),
            "home" => self.move_home(key.shift),
            "end" => self.move_end(key.shift),
            "space" if !key.ctrl && !key.meta => self.insert_str(" "),
            _ if key.printable && !key.ctrl && !key.meta && !key.sequence.is_empty() => {
                self.insert_str(&key.sequence)
            }
            _ => {}
        }
    }
}

pub struct FormModal {
    /// Existing connection when editing; preserves id/timestamps.
    pub existing: Option<ConnectionConfig>,
    pub state: FormState,
    pub focus: FormFocus,
    pub name_input: TextInput,
    pub host_input: TextInput,
    pub port_input: TextInput,
    pub username_input: TextInput,
    pub key_path_input: TextInput,
    pub password_edit: PasswordEdit,
    pub passphrase_edit: PasswordEdit,
    pub reveal_password: bool,
    pub error: Option<String>,
    pub submitting: bool,
    pub deleting: bool,
    pub status_note: Option<String>,
}

impl FormModal {
    pub fn new(existing: Option<ConnectionConfig>) -> Self {
        let state = create_form_state(existing.as_ref());
        let password_edit = PasswordEdit::new(&state.password);
        let passphrase_edit = PasswordEdit::new(&state.passphrase);
        Self {
            name_input: TextInput::new(&state.name),
            host_input: TextInput::new(&state.host),
            port_input: TextInput::new(&state.port),
            username_input: TextInput::new(&state.username),
            key_path_input: TextInput::new(&state.private_key_path),
            password_edit,
            passphrase_edit,
            existing,
            state,
            focus: FormFocus::Name,
            reveal_password: false,
            error: None,
            submitting: false,
            deleting: false,
            status_note: None,
        }
    }

    pub fn is_editing(&self) -> bool {
        self.existing.is_some()
    }

    pub fn form_field_index(&self) -> i32 {
        self.focus.form_field_index()
    }

    pub fn title(&self) -> &'static str {
        if self.is_editing() {
            "Edit Connection"
        } else {
            "New Connection"
        }
    }

    fn auth(&self) -> AuthType {
        self.state.auth_type
    }

    pub fn sync_state(&mut self) {
        self.state.name = self.name_input.text();
        self.state.host = self.host_input.text();
        self.state.port = self.port_input.text();
        self.state.username = self.username_input.text();
        self.state.private_key_path = self.key_path_input.text();
        self.state.password = self.password_edit.password.clone();
        self.state.passphrase = self.passphrase_edit.password.clone();
    }

    fn apply_keyboard_selection_for_focus(&mut self) {
        match self.focus {
            FormFocus::Name => self.name_input.select_all(),
            FormFocus::Host => self.host_input.select_all(),
            FormFocus::Port => self.port_input.select_all(),
            FormFocus::Username => self.username_input.select_all(),
            FormFocus::KeyPath => self.key_path_input.select_all(),
            FormFocus::Password => {
                self.sync_state();
                self.password_edit = PasswordEdit::new(&self.state.password);
            }
            FormFocus::Passphrase => {
                self.sync_state();
                self.passphrase_edit = PasswordEdit::new(&self.state.passphrase);
            }
            _ => {}
        }
    }

    fn input_mut(&mut self, focus: FormFocus) -> Option<&mut TextInput> {
        match focus {
            FormFocus::Name => Some(&mut self.name_input),
            FormFocus::Host => Some(&mut self.host_input),
            FormFocus::Port => Some(&mut self.port_input),
            FormFocus::Username => Some(&mut self.username_input),
            FormFocus::KeyPath => Some(&mut self.key_path_input),
            _ => None,
        }
    }

    pub fn focus_field_keyboard(&mut self, focus: FormFocus) {
        self.sync_state();
        self.focus = focus;
        self.reveal_password = false;
        self.apply_keyboard_selection_for_focus();
    }

    /// Focus a field via mouse. `offset` is the character offset inside the
    /// clicked input (does not select all).
    pub fn focus_field_mouse(&mut self, focus: FormFocus, offset: Option<usize>) {
        self.sync_state();
        self.focus = focus;
        self.reveal_password = false;
        match focus {
            FormFocus::Name
            | FormFocus::Host
            | FormFocus::Port
            | FormFocus::Username
            | FormFocus::KeyPath => {
                if let Some(input) = self.input_mut(focus) {
                    let pos = offset.unwrap_or(input.len());
                    input.set_cursor(pos);
                }
            }
            FormFocus::Password => {
                let mut edit = PasswordEdit::new(&self.state.password);
                edit.replace_on_type = false;
                edit.cursor = offset.unwrap_or(edit.char_len()).min(edit.char_len());
                self.password_edit = edit;
            }
            FormFocus::Passphrase => {
                let mut edit = PasswordEdit::new(&self.state.passphrase);
                edit.replace_on_type = false;
                edit.cursor = offset.unwrap_or(edit.char_len()).min(edit.char_len());
                self.passphrase_edit = edit;
            }
            _ => {}
        }
    }

    /// Character index under a mouse click in an editable field. The field
    /// rect includes the one-cell left inset used by the input box; text is
    /// rendered from `rect.x + 1` and may be horizontally scrolled.
    pub fn text_offset_at_column(
        &self,
        focus: FormFocus,
        rect: Rect,
        column: u16,
    ) -> Option<usize> {
        let width = usize::from(rect.width.saturating_sub(1));
        if width == 0 {
            return None;
        }
        let local = usize::from(column.saturating_sub(rect.x.saturating_add(1)));
        match focus {
            FormFocus::Name
            | FormFocus::Host
            | FormFocus::Port
            | FormFocus::Username
            | FormFocus::KeyPath => {
                let input = match focus {
                    FormFocus::Name => &self.name_input,
                    FormFocus::Host => &self.host_input,
                    FormFocus::Port => &self.port_input,
                    FormFocus::Username => &self.username_input,
                    FormFocus::KeyPath => &self.key_path_input,
                    _ => unreachable!(),
                };
                Some(text_index_at_column(
                    &input.chars,
                    input.cursor,
                    width,
                    local,
                ))
            }
            FormFocus::Password => {
                let chars = secret_chars(&self.password_edit, self.reveal_password);
                Some(text_index_at_column(
                    &chars,
                    self.password_edit.safe_cursor(),
                    width,
                    local,
                ))
            }
            FormFocus::Passphrase => {
                let chars = secret_chars(&self.passphrase_edit, false);
                Some(text_index_at_column(
                    &chars,
                    self.passphrase_edit.safe_cursor(),
                    width,
                    local,
                ))
            }
            _ => None,
        }
    }

    /// Update a mouse drag selection for an editable field.
    pub fn select_text_mouse(&mut self, focus: FormFocus, anchor: usize, cursor: usize) {
        match focus {
            FormFocus::Name
            | FormFocus::Host
            | FormFocus::Port
            | FormFocus::Username
            | FormFocus::KeyPath => {
                if let Some(input) = self.input_mut(focus) {
                    let len = input.len();
                    input.anchor = Some(anchor.min(len));
                    input.cursor = cursor.min(len);
                }
            }
            FormFocus::Password => {
                self.password_edit.set_mouse_selection(anchor, cursor);
            }
            FormFocus::Passphrase => {
                self.passphrase_edit.set_mouse_selection(anchor, cursor);
            }
            _ => {}
        }
    }

    /// Clear a collapsed mouse selection after release.
    pub fn finish_mouse_selection(&mut self, focus: FormFocus) {
        match focus {
            FormFocus::Password => {
                if self.password_edit.selection().is_none() {
                    self.password_edit.clear_selection();
                }
            }
            FormFocus::Passphrase => {
                if self.passphrase_edit.selection().is_none() {
                    self.passphrase_edit.clear_selection();
                }
            }
            _ => {
                if let Some(input) = self
                    .input_mut(focus)
                    .filter(|input| input.selection().is_none())
                {
                    input.clear_selection();
                }
            }
        }
    }

    pub fn toggle_auth_type(&mut self) {
        let next = match self.state.auth_type {
            AuthType::Key => AuthType::Password,
            AuthType::Password => AuthType::Key,
        };
        self.set_auth_type(next);
    }

    pub fn move_focus(&mut self, forward: bool) {
        let auth = self.auth();
        let has_existing = self.is_editing();
        let next = if forward {
            self.focus.next(auth, has_existing)
        } else {
            self.focus.previous(auth, has_existing)
        };
        self.focus_field_keyboard(next);
    }

    pub fn set_auth_type(&mut self, auth: AuthType) {
        self.sync_state();
        self.state.auth_type = auth;
        self.reveal_password = false;
        self.focus = FormFocus::Auth;
    }

    pub fn set_reveal_password(&mut self, reveal: bool) {
        self.reveal_password = reveal;
    }

    pub fn paste_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.focus {
            FormFocus::Name
            | FormFocus::Host
            | FormFocus::Port
            | FormFocus::Username
            | FormFocus::KeyPath => {
                let cleaned: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                if let Some(input) = self.input_mut(self.focus) {
                    input.insert_str(&cleaned);
                }
                self.sync_state();
            }
            FormFocus::Password => {
                self.password_edit = apply_password_paste(&self.password_edit, text);
                self.state.password = self.password_edit.password.clone();
            }
            FormFocus::Passphrase => {
                self.passphrase_edit = apply_password_paste(&self.passphrase_edit, text);
                self.state.passphrase = self.passphrase_edit.password.clone();
            }
            _ => {}
        }
    }

    fn password_key_input(key: &NormalizedKey) -> PasswordKeyInput {
        PasswordKeyInput {
            name: key.name.clone(),
            sequence: if key.sequence.is_empty() {
                None
            } else {
                Some(key.sequence.clone())
            },
            ctrl: key.ctrl,
            meta: key.meta,
            option: false,
        }
    }

    /// Route a key that matched no keymap binding to the focused control.
    pub fn handle_unmatched_key(&mut self, key: &NormalizedKey) {
        match self.focus {
            FormFocus::Name
            | FormFocus::Host
            | FormFocus::Port
            | FormFocus::Username
            | FormFocus::KeyPath => {
                if let Some(input) = self.input_mut(self.focus) {
                    input.apply_key(key);
                }
                self.sync_state();
            }
            FormFocus::Password => {
                let next = apply_password_key(&self.password_edit, &Self::password_key_input(key));
                self.password_edit = next;
                self.state.password = self.password_edit.password.clone();
            }
            FormFocus::Passphrase => {
                let next =
                    apply_password_key(&self.passphrase_edit, &Self::password_key_input(key));
                self.passphrase_edit = next;
                self.state.passphrase = self.passphrase_edit.password.clone();
            }
            FormFocus::Auth | FormFocus::Save | FormFocus::Cancel | FormFocus::Delete => {}
        }
    }

    /// Validate and build a connection config. On failure stores the first
    /// validation error for rendering and returns all errors.
    pub fn try_build(&mut self) -> Result<ConnectionConfig, Vec<String>> {
        self.sync_state();
        let errors = validate_form(&self.state);
        if !errors.is_empty() {
            self.error = Some(errors[0].clone());
            return Err(errors);
        }
        match build_connection_config(&self.state, self.existing.as_ref()) {
            Some(config) => {
                self.error = None;
                Ok(config)
            }
            None => {
                let message = "Invalid connection".to_string();
                self.error = Some(message.clone());
                Err(vec![message])
            }
        }
    }

    pub fn show_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }
}

#[derive(Clone, Debug, Default)]
pub struct FormHitAreas {
    pub popup: Rect,
    pub fields: Vec<(FormFocus, Rect)>,
    pub auth_key: Rect,
    pub auth_password: Rect,
    pub save: Rect,
    pub cancel: Rect,
    pub delete: Option<Rect>,
    pub eye: Option<Rect>,
}

pub fn form_popup_rect(screen: Rect, is_key: bool) -> Rect {
    let width = screen
        .width
        .saturating_sub(4)
        .min(72)
        .max(30.min(screen.width));
    let rows: u16 = if is_key { 10 } else { 9 };
    let height = (rows + 2).min(screen.height.max(1));
    let x = screen.x + screen.width.saturating_sub(width) / 2;
    let y = screen.y + screen.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(screen.width), height)
}

fn draw_label(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, focused: bool) {
    let fg = if focused {
        theme::CYAN
    } else {
        theme::TEXT_DIM
    };
    buf.set_style(
        Rect::new(x, y, width, 1),
        Style::default().fg(fg).bg(theme::BG),
    );
    buf.set_stringn(
        x,
        y,
        truncate_display(text, usize::from(width)),
        usize::from(width),
        Style::default().fg(fg).bg(theme::BG),
    );
}

fn draw_input_box(buf: &mut Buffer, rect: Rect, focused: bool) {
    let bg = if focused {
        theme::SURFACE_ACTIVE
    } else {
        theme::SURFACE
    };
    buf.set_style(rect, Style::default().bg(bg).fg(theme::TEXT));
    if focused {
        buf.set_stringn(
            rect.x,
            rect.y,
            "▏",
            1,
            Style::default().fg(theme::BORDER_ACTIVE).bg(bg),
        );
    }
}

fn char_display_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch)
        .unwrap_or(1)
        .max(1)
}

/// First character shown when a single-line field of `width` cells keeps the
/// cursor visible. Wide characters count as two cells.
fn visible_text_start(chars: &[char], cursor: usize, width: usize) -> usize {
    if width == 0 || chars.is_empty() {
        return 0;
    }
    let cursor = cursor.min(chars.len());
    let cursor_width = if cursor < chars.len() {
        char_display_width(chars[cursor]).min(width)
    } else {
        1
    };
    let mut used = cursor_width;
    let mut start = cursor;
    while start > 0 {
        let w = char_display_width(chars[start - 1]);
        if used + w > width {
            break;
        }
        used += w;
        start -= 1;
    }
    start
}

/// Character index under `col` (0-based cell inside the text area), using the
/// same horizontal viewport as rendering.
fn text_index_at_column(chars: &[char], cursor: usize, width: usize, col: usize) -> usize {
    if chars.is_empty() || width == 0 {
        return 0;
    }
    let start = visible_text_start(chars, cursor, width);
    let mut x = 0usize;
    for (index, ch) in chars.iter().enumerate().skip(start) {
        if x >= width {
            return index;
        }
        let w = char_display_width(*ch);
        let next = x + w;
        if col < next {
            return if col < x + w.div_ceil(2) {
                index
            } else {
                index + 1
            };
        }
        x = next;
    }
    chars.len()
}

fn secret_chars(edit: &PasswordEdit, reveal: bool) -> Vec<char> {
    if reveal {
        edit.password.chars().collect()
    } else {
        edit.password.chars().map(|_| '\u{2022}').collect()
    }
}

fn draw_text_content(
    buf: &mut Buffer,
    rect: Rect,
    chars: &[char],
    cursor: usize,
    selection: Option<(usize, usize)>,
    focused: bool,
    selected_all_when_replace: bool,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let bg = if focused {
        theme::SURFACE_ACTIVE
    } else {
        theme::SURFACE
    };
    let width = usize::from(rect.width);
    let cursor = cursor.min(chars.len());
    let start = visible_text_start(chars, cursor, width);
    let mut col = 0usize;
    let mut index = start;
    while col < width && index < chars.len() {
        let ch = chars[index];
        let selected = selection
            .map(|(s, e)| index >= s && index < e)
            .unwrap_or(selected_all_when_replace);
        let is_cursor = focused && index == cursor && !selected_all_when_replace;
        let style = if is_cursor
            || (focused && selected_all_when_replace && index == cursor.saturating_sub(1))
        {
            Style::default()
                .fg(theme::BG)
                .bg(theme::BORDER_ACTIVE)
                .add_modifier(Modifier::BOLD)
        } else if selected {
            Style::default().fg(theme::TEXT).bg(theme::SELECTION)
        } else {
            Style::default().fg(theme::TEXT).bg(bg)
        };
        let w = char_display_width(ch);
        if col + w > width {
            break;
        }
        buf.set_stringn(rect.x + col as u16, rect.y, ch.to_string(), w, style);
        col += w;
        index += 1;
    }
    if focused && (cursor >= chars.len() || selected_all_when_replace) && col < width {
        let style = Style::default()
            .fg(theme::BG)
            .bg(theme::BORDER_ACTIVE)
            .add_modifier(Modifier::BOLD);
        buf.set_stringn(rect.x + col as u16, rect.y, " ", 1, style);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_secret_content(
    buf: &mut Buffer,
    rect: Rect,
    edit: &PasswordEdit,
    reveal: bool,
    focused: bool,
) {
    let chars = secret_chars(edit, reveal);
    let cursor = edit.safe_cursor();
    let highlight_all = focused && edit.replace_on_type && !chars.is_empty();
    draw_text_content(
        buf,
        rect,
        &chars,
        cursor,
        edit.selection(),
        focused,
        highlight_all,
    );
}

/// Draw the connection form modal. Returns hit rectangles for mouse handling.
pub fn draw_connection_form(screen: Rect, buf: &mut Buffer, form: &FormModal) -> FormHitAreas {
    let is_key = form.state.auth_type == AuthType::Key;
    let rect = form_popup_rect(screen, is_key);
    let mut hits = FormHitAreas {
        popup: rect,
        ..Default::default()
    };
    if rect.width < 10 || rect.height < 6 {
        return hits;
    }
    Clear.render(rect, buf);
    buf.set_style(rect, Style::default().bg(theme::BG).fg(theme::TEXT));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER_ACTIVE).bg(theme::BG))
        .style(Style::default().bg(theme::BG).fg(theme::TEXT))
        .title(format!(" {} ", form.title()));
    let inner = block.inner(rect);
    Widget::render(block, rect, buf);
    if inner.width < 8 || inner.height < 4 {
        return hits;
    }

    let label_w = 12u16.min(inner.width / 3).max(4);
    let field_x = inner.x + label_w + 1;
    let field_right = inner.right().saturating_sub(1);
    let field_w = field_right.saturating_sub(field_x).max(1);
    let inner_bottom = inner.bottom();

    let mut row = inner.y;
    let draw_row = |buf: &mut Buffer,
                    row_y: u16,
                    label: &str,
                    focus: FormFocus,
                    hits: &mut FormHitAreas,
                    draw: &mut dyn FnMut(&mut Buffer, Rect, bool)| {
        if row_y >= inner_bottom.saturating_sub(1) {
            return;
        }
        draw_label(buf, inner.x + 1, row_y, label_w, label, form.focus == focus);
        let rect = Rect::new(
            field_x,
            row_y,
            field_w.min(inner.right().saturating_sub(field_x)),
            1,
        );
        draw(buf, rect, form.focus == focus);
        hits.fields.push((focus, rect));
    };

    if row < inner_bottom.saturating_sub(1) {
        draw_row(
            buf,
            row,
            "Name",
            FormFocus::Name,
            &mut hits,
            &mut |buf, rect, focused| {
                draw_input_box(buf, rect, focused);
                draw_text_content(
                    buf,
                    Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                    &form.name_input.chars,
                    form.name_input.cursor,
                    form.name_input.selection(),
                    focused,
                    false,
                );
            },
        );
        row += 1;
    }
    if row < inner_bottom.saturating_sub(1) {
        draw_row(
            buf,
            row,
            "Host",
            FormFocus::Host,
            &mut hits,
            &mut |buf, rect, focused| {
                draw_input_box(buf, rect, focused);
                draw_text_content(
                    buf,
                    Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                    &form.host_input.chars,
                    form.host_input.cursor,
                    form.host_input.selection(),
                    focused,
                    false,
                );
            },
        );
        row += 1;
    }
    if row < inner_bottom.saturating_sub(1) {
        draw_row(
            buf,
            row,
            "Port",
            FormFocus::Port,
            &mut hits,
            &mut |buf, rect, focused| {
                draw_input_box(buf, rect, focused);
                draw_text_content(
                    buf,
                    Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                    &form.port_input.chars,
                    form.port_input.cursor,
                    form.port_input.selection(),
                    focused,
                    false,
                );
            },
        );
        row += 1;
    }
    if row < inner_bottom.saturating_sub(1) {
        draw_row(
            buf,
            row,
            "Username",
            FormFocus::Username,
            &mut hits,
            &mut |buf, rect, focused| {
                draw_input_box(buf, rect, focused);
                draw_text_content(
                    buf,
                    Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                    &form.username_input.chars,
                    form.username_input.cursor,
                    form.username_input.selection(),
                    focused,
                    false,
                );
            },
        );
        row += 1;
    }

    // Auth toggle row.
    if row < inner_bottom.saturating_sub(1) {
        let focused = form.focus == FormFocus::Auth;
        draw_label(buf, inner.x + 1, row, label_w, "Auth", focused);
        let key_active = form.state.auth_type == AuthType::Key;
        let key_label = if key_active { "● Key" } else { "○ Key" };
        let pass_label = if key_active {
            "○ Password"
        } else {
            "● Password"
        };
        let key_x = field_x + 1;
        let key_w = 8u16.min(field_w);
        let key_style = Style::default()
            .fg(if key_active {
                theme::CYAN
            } else {
                theme::TEXT_DIM
            })
            .bg(if focused {
                theme::SURFACE_ACTIVE
            } else {
                theme::SURFACE
            });
        buf.set_style(
            Rect::new(
                key_x,
                row,
                key_w.min(inner.right().saturating_sub(key_x)),
                1,
            ),
            key_style,
        );
        buf.set_stringn(key_x, row, key_label, usize::from(key_w), key_style);
        let pass_x = key_x + key_w + 2;
        let pass_w = field_right.saturating_sub(pass_x).min(14);
        let pass_style = Style::default()
            .fg(if !key_active {
                theme::CYAN
            } else {
                theme::TEXT_DIM
            })
            .bg(if focused {
                theme::SURFACE_ACTIVE
            } else {
                theme::SURFACE
            });
        buf.set_style(Rect::new(pass_x, row, pass_w, 1), pass_style);
        buf.set_stringn(pass_x, row, pass_label, usize::from(pass_w), pass_style);
        hits.auth_key = Rect::new(key_x, row, key_w, 1);
        hits.auth_password = Rect::new(pass_x, row, pass_w, 1);
        hits.fields
            .push((FormFocus::Auth, Rect::new(field_x, row, field_w, 1)));
        row += 1;
    }

    if is_key {
        if row < inner_bottom.saturating_sub(1) {
            draw_row(
                buf,
                row,
                "Key Path",
                FormFocus::KeyPath,
                &mut hits,
                &mut |buf, rect, focused| {
                    draw_input_box(buf, rect, focused);
                    draw_text_content(
                        buf,
                        Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                        &form.key_path_input.chars,
                        form.key_path_input.cursor,
                        form.key_path_input.selection(),
                        focused,
                        false,
                    );
                },
            );
            row += 1;
        }
        if row < inner_bottom.saturating_sub(1) {
            draw_row(
                buf,
                row,
                "Passphrase",
                FormFocus::Passphrase,
                &mut hits,
                &mut |buf, rect, focused| {
                    draw_input_box(buf, rect, focused);
                    draw_secret_content(
                        buf,
                        Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(1), 1),
                        &form.passphrase_edit,
                        false,
                        focused,
                    );
                },
            );
            row += 1;
        }
    } else if row < inner_bottom.saturating_sub(1) {
        let focused = form.focus == FormFocus::Password;
        let label_y = row;
        draw_label(buf, inner.x + 1, label_y, label_w, "Password", focused);
        let input_rect = Rect::new(field_x, label_y, field_w.saturating_sub(3).max(1), 1);
        draw_input_box(buf, input_rect, focused);
        draw_secret_content(
            buf,
            Rect::new(
                input_rect.x + 1,
                input_rect.y,
                input_rect.width.saturating_sub(1),
                1,
            ),
            &form.password_edit,
            form.reveal_password,
            focused,
        );
        hits.fields.push((FormFocus::Password, input_rect));
        let eye_x = field_right.saturating_sub(2);
        let eye_rect = Rect::new(eye_x, label_y, 2, 1);
        let eye_style = Style::default()
            .fg(if form.reveal_password {
                theme::CYAN
            } else {
                theme::TEXT_DIM
            })
            .bg(theme::SURFACE);
        buf.set_stringn(eye_x, label_y, "👁", 2, eye_style);
        hits.eye = Some(eye_rect);
        row += 1;
    }

    // Error line.
    let error_y = row.min(inner_bottom.saturating_sub(2));
    if let Some(error) = &form.error {
        buf.set_stringn(
            inner.x + 1,
            error_y,
            truncate_display(
                &format!(" {error}"),
                usize::from(inner.width.saturating_sub(2)),
            ),
            usize::from(inner.width.saturating_sub(2)),
            Style::default().fg(theme::RED).bg(theme::BG),
        );
    } else if let Some(note) = &form.status_note {
        buf.set_stringn(
            inner.x + 1,
            error_y,
            truncate_display(
                &format!(" {note}"),
                usize::from(inner.width.saturating_sub(2)),
            ),
            usize::from(inner.width.saturating_sub(2)),
            Style::default().fg(theme::TEXT_DIM).bg(theme::BG),
        );
    }

    // Buttons on the last interior row.
    let button_y = inner_bottom.saturating_sub(1);
    let mut labels: Vec<(FormFocus, String, usize)> = vec![
        (FormFocus::Save, " Save ".to_string(), 0),
        (FormFocus::Cancel, " Cancel ".to_string(), 1),
    ];
    if form.is_editing() {
        labels.push((FormFocus::Delete, " Delete ".to_string(), 2));
    }
    let widths: Vec<u16> = labels
        .iter()
        .map(|(_, label, _)| {
            unicode_width::UnicodeWidthStr::width(format!("[{label}]").as_str()) as u16
        })
        .collect();
    let gap = 2u16;
    let total: u16 = widths.iter().sum::<u16>() + gap * (labels.len().saturating_sub(1) as u16);
    let mut x = inner.x + inner.width.saturating_sub(total) / 2;
    for ((focus, label, index), width) in labels.iter().zip(widths.iter()) {
        if *width == 0 {
            continue;
        }
        let rect = Rect::new(x, button_y, *width, 1);
        let selected = form.focus == *focus;
        let base_fg = match index {
            0 => theme::GREEN,
            1 => theme::TEXT_DIM,
            _ => theme::RED,
        };
        let style = if selected {
            Style::default()
                .fg(theme::BG)
                .bg(theme::BORDER_ACTIVE)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(base_fg).bg(theme::BG)
        };
        buf.set_stringn(
            rect.x,
            rect.y,
            format!("[{label}]"),
            usize::from(rect.width),
            style,
        );
        match focus {
            FormFocus::Save => hits.save = rect,
            FormFocus::Cancel => hits.cancel = rect,
            FormFocus::Delete => hits.delete = Some(rect),
            _ => {}
        }
        x = x.saturating_add(*width + gap);
    }

    hits
}

/// Convenience for tests: wrap a form in a standalone buffer render.
pub fn render_form_to_buffer(area: Rect, form: &FormModal) -> (Buffer, FormHitAreas) {
    let mut buf = Buffer::empty(area);
    buf.set_style(area, Style::default().bg(theme::BG).fg(theme::TEXT));
    let hits = draw_connection_form(area, &mut buf, form);
    (buf, hits)
}
