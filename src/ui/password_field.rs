//! Hand-written masked password field model.
//!
//! All transitions are pure and operate on character indices so multi-byte
//! characters are handled safely.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordEdit {
    pub password: String,
    /// Cursor position in characters (0..=char count).
    pub cursor: usize,
    /// Selection anchor for mouse drag selection.
    pub anchor: Option<usize>,
    /// First keystroke after focusing replaces the existing value.
    pub replace_on_type: bool,
}

impl PasswordEdit {
    pub fn new(password: &str) -> Self {
        let cursor = password.chars().count();
        Self {
            password: password.to_string(),
            cursor,
            anchor: None,
            replace_on_type: true,
        }
    }

    pub fn char_len(&self) -> usize {
        self.password.chars().count()
    }

    /// Cursor clamped to the current value length.
    pub fn safe_cursor(&self) -> usize {
        self.cursor.min(self.char_len())
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let len = self.char_len();
        let cursor = self.cursor.min(len);
        let anchor = anchor.min(len);
        if anchor == cursor {
            None
        } else {
            Some((anchor.min(cursor), anchor.max(cursor)))
        }
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn set_mouse_selection(&mut self, anchor: usize, cursor: usize) {
        let len = self.char_len();
        self.anchor = Some(anchor.min(len));
        self.cursor = cursor.min(len);
        self.replace_on_type = false;
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((start, end)) = self.selection() {
            let chars: Vec<char> = self.password.chars().collect();
            self.password = chars[..start].iter().chain(chars[end..].iter()).collect();
            self.cursor = start;
            self.anchor = None;
            true
        } else {
            false
        }
    }

    pub fn set_cursor_from_end_offset(&mut self, from_end: usize) {
        self.cursor = self.char_len().saturating_sub(from_end);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordKeyInput {
    pub name: String,
    pub sequence: Option<String>,
    pub ctrl: bool,
    pub meta: bool,
    pub option: bool,
}

impl PasswordKeyInput {
    pub fn key(name: &str, sequence: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            sequence: sequence.map(str::to_string),
            ctrl: false,
            meta: false,
            option: false,
        }
    }
}

/// Whether the key event produces a printable character to insert.
pub fn is_printable_password_key(key: &PasswordKeyInput) -> bool {
    let Some(sequence) = key.sequence.as_deref() else {
        return false;
    };
    if key.ctrl || key.meta || key.option {
        return false;
    }
    let printable_name = key.name == "space" || key.name.chars().count() == 1;
    if !printable_name {
        return false;
    }
    let mut chars = sequence.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    (first as u32) >= 0x20 && first != '\x7f'
}

fn insert_at_chars(value: &str, char_pos: usize, insert: &str) -> (String, usize) {
    let byte_pos = value
        .char_indices()
        .nth(char_pos)
        .map(|(idx, _)| idx)
        .unwrap_or(value.len());
    let mut out = String::with_capacity(value.len() + insert.len());
    out.push_str(&value[..byte_pos]);
    out.push_str(insert);
    out.push_str(&value[byte_pos..]);
    (out, char_pos + insert.chars().count())
}

fn remove_before(value: &str, char_pos: usize) -> Option<(String, usize)> {
    if char_pos == 0 {
        return None;
    }
    let chars: Vec<char> = value.chars().collect();
    let mut out: String = chars[..char_pos - 1].iter().collect();
    out.extend(chars[char_pos..].iter());
    Some((out, char_pos - 1))
}

fn remove_at(value: &str, char_pos: usize) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    if char_pos >= chars.len() {
        return None;
    }
    let mut out: String = chars[..char_pos].iter().collect();
    out.extend(chars[char_pos + 1..].iter());
    Some(out)
}

/// Apply a key press to the password buffer without mutating the input.
pub fn apply_password_key(edit: &PasswordEdit, key: &PasswordKeyInput) -> PasswordEdit {
    let mut next = edit.clone();
    // Clamp a possibly stale cursor before doing anything.
    next.cursor = next.safe_cursor();
    if let Some(anchor) = next.anchor {
        next.anchor = Some(anchor.min(next.char_len()));
    }

    match key.name.as_str() {
        "left" => {
            next.replace_on_type = false;
            next.cursor = next
                .selection()
                .map(|(start, _)| start)
                .unwrap_or_else(|| next.cursor.saturating_sub(1));
            next.anchor = None;
        }
        "right" => {
            next.replace_on_type = false;
            next.cursor = next
                .selection()
                .map(|(_, end)| end)
                .unwrap_or_else(|| (next.cursor + 1).min(next.char_len()));
            next.anchor = None;
        }
        "home" => {
            next.replace_on_type = false;
            next.cursor = 0;
            next.anchor = None;
        }
        "end" => {
            next.replace_on_type = false;
            next.cursor = next.char_len();
            next.anchor = None;
        }
        "backspace" => {
            if next.replace_on_type {
                next.password.clear();
                next.cursor = 0;
                next.anchor = None;
            } else if next.delete_selection() {
                // Selection removed; cursor is already at its start.
            } else if let Some((password, cursor)) = remove_before(&next.password, next.cursor) {
                next.password = password;
                next.cursor = cursor;
                next.anchor = None;
            }
            next.replace_on_type = false;
        }
        "delete" => {
            if !next.replace_on_type {
                if next.delete_selection() {
                    // Selection removed.
                } else if let Some(password) = remove_at(&next.password, next.cursor) {
                    next.password = password;
                    next.anchor = None;
                }
            }
            next.replace_on_type = false;
        }
        _ => {
            if is_printable_password_key(key) {
                let ch = key.sequence.as_deref().unwrap_or_default();
                if next.replace_on_type {
                    next.password = ch.to_string();
                    next.cursor = ch.chars().count();
                    next.anchor = None;
                } else {
                    next.delete_selection();
                    let (password, cursor) = insert_at_chars(&next.password, next.cursor, ch);
                    next.password = password;
                    next.cursor = cursor;
                    next.anchor = None;
                }
                next.replace_on_type = false;
            }
        }
    }
    next
}

/// Apply pasted text (newlines removed) to the password buffer.
pub fn apply_password_paste(edit: &PasswordEdit, text: &str) -> PasswordEdit {
    let clean: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    if clean.is_empty() {
        return edit.clone();
    }
    let mut next = edit.clone();
    next.cursor = next.safe_cursor();
    if next.replace_on_type {
        next.password.clear();
        next.cursor = 0;
        next.anchor = None;
        next.replace_on_type = false;
    } else {
        next.delete_selection();
    }
    let (password, cursor) = insert_at_chars(&next.password, next.cursor, &clean);
    next.password = password;
    next.cursor = cursor;
    next.anchor = None;
    next
}
