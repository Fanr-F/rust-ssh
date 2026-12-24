//! Keyboard/paste encoding for a remote xterm-compatible PTY and routing for
//! PageUp/PageDown between local scrollback and remote full-screen programs.

use crate::keymap::NormalizedKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageDirection {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRoute {
    /// Remote is in the alternate screen: forward the key to the remote app.
    ForwardRemote,
    /// Scroll the local scrollback viewport.
    ScrollLocal,
}

/// PageUp/PageDown route: Shift always scrolls locally; otherwise alternate
/// screen forwards to the remote, normal screen scrolls locally.
pub fn page_key_route(alt_screen_active: bool, shift: bool) -> PageRoute {
    if shift {
        PageRoute::ScrollLocal
    } else if alt_screen_active {
        PageRoute::ForwardRemote
    } else {
        PageRoute::ScrollLocal
    }
}

/// Scroll step for PageUp/PageDown: viewport height - 1, at least 1.
pub fn scroll_step(viewport_rows: u16) -> usize {
    usize::from(viewport_rows.saturating_sub(1).max(1))
}

fn modifier_param(ctrl: bool, shift: bool, meta: bool) -> u8 {
    1 + u8::from(shift) + (u8::from(meta) * 2) + (u8::from(ctrl) * 4)
}

fn cursor_key(final_byte: char, ctrl: bool, shift: bool, meta: bool, app_cursor: bool) -> Vec<u8> {
    let modified = ctrl || shift || meta;
    if modified {
        format!("\x1b[1;{}{}", modifier_param(ctrl, shift, meta), final_byte).into_bytes()
    } else if app_cursor {
        format!("\x1bO{final_byte}").into_bytes()
    } else {
        format!("\x1b[{final_byte}").into_bytes()
    }
}

fn tilde_key(code: u32, ctrl: bool, shift: bool, meta: bool) -> Vec<u8> {
    if ctrl || shift || meta {
        format!("\x1b[{code};{}~", modifier_param(ctrl, shift, meta)).into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn function_key_ss3(final_byte: char, ctrl: bool, shift: bool, meta: bool) -> Vec<u8> {
    if ctrl || shift || meta {
        format!("\x1b[1;{}{}", modifier_param(ctrl, shift, meta), final_byte).into_bytes()
    } else {
        format!("\x1bO{final_byte}").into_bytes()
    }
}

fn ctrl_byte(name: &str, sequence: &str) -> Option<Vec<u8>> {
    let ch = if name.chars().count() == 1 {
        name.chars().next()
    } else {
        sequence.chars().next()
    }?;
    let byte = match ch {
        'a'..='z' => (ch as u8) & 0x1f,
        'A'..='Z' => ((ch as u8) | 0x20) & 0x1f,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 27,
        '\\' | '4' => 28,
        ']' | '5' => 29,
        '^' | '6' => 30,
        '_' | '7' | '/' => 31,
        '?' | '8' => 127,
        _ => return None,
    };
    Some(vec![byte])
}

/// Encode a normalized key event into xterm bytes for the remote PTY.
/// Unmatched keys are never dropped: they are encoded here and sent to the
/// remote shell when the terminal has focus.
pub fn encode_key(key: &NormalizedKey, app_cursor: bool) -> Vec<u8> {
    let ctrl = key.ctrl;
    let shift = key.shift;
    let meta = key.meta;
    let name = key.name.as_str();

    if key.printable {
        let mut bytes = key.sequence.as_bytes().to_vec();
        if meta {
            let mut prefixed = vec![0x1b];
            prefixed.append(&mut bytes);
            return prefixed;
        }
        return bytes;
    }

    if ctrl {
        if let Some(bytes) = ctrl_byte(name, &key.sequence) {
            if meta {
                let mut prefixed = vec![0x1b];
                prefixed.extend(bytes);
                return prefixed;
            }
            return bytes;
        }
    }

    let base: Vec<u8> = match name {
        "enter" | "return" => vec![b'\r'],
        "tab" => {
            if shift {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            }
        }
        "backspace" => vec![0x7f],
        "escape" | "esc" => vec![0x1b],
        "space" => vec![b' '],
        "up" => cursor_key('A', ctrl, shift, meta, app_cursor),
        "down" => cursor_key('B', ctrl, shift, meta, app_cursor),
        "right" => cursor_key('C', ctrl, shift, meta, app_cursor),
        "left" => cursor_key('D', ctrl, shift, meta, app_cursor),
        "home" => cursor_key('H', ctrl, shift, meta, app_cursor),
        "end" => cursor_key('F', ctrl, shift, meta, app_cursor),
        "insert" => tilde_key(2, ctrl, shift, meta),
        "delete" => tilde_key(3, ctrl, shift, meta),
        "pageup" => tilde_key(5, ctrl, shift, meta),
        "pagedown" => tilde_key(6, ctrl, shift, meta),
        "f1" => function_key_ss3('P', ctrl, shift, meta),
        "f2" => function_key_ss3('Q', ctrl, shift, meta),
        "f3" => function_key_ss3('R', ctrl, shift, meta),
        "f4" => function_key_ss3('S', ctrl, shift, meta),
        "f5" => tilde_key(15, ctrl, shift, meta),
        "f6" => tilde_key(17, ctrl, shift, meta),
        "f7" => tilde_key(18, ctrl, shift, meta),
        "f8" => tilde_key(19, ctrl, shift, meta),
        "f9" => tilde_key(20, ctrl, shift, meta),
        "f10" => tilde_key(21, ctrl, shift, meta),
        "f11" => tilde_key(23, ctrl, shift, meta),
        "f12" => tilde_key(24, ctrl, shift, meta),
        _ => {
            if !key.sequence.is_empty() && !ctrl {
                let mut bytes = key.sequence.as_bytes().to_vec();
                if meta {
                    let mut prefixed = vec![0x1b];
                    prefixed.append(&mut bytes);
                    return prefixed;
                }
                return bytes;
            }
            Vec::new()
        }
    };

    // Meta is already folded into modifier parameters for cursor/tilde keys;
    // for tab/enter/backspace etc. an Alt prefix is the xterm convention.
    if meta
        && matches!(
            name,
            "enter" | "return" | "tab" | "backspace" | "escape" | "esc"
        )
    {
        let mut prefixed = vec![0x1b];
        prefixed.extend(base);
        return prefixed;
    }
    base
}

/// Normalize clipboard text for a remote shell: CRLF/CR become LF and trailing
/// newlines are dropped so paste does not execute immediately.
pub fn normalize_paste_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized.trim_end_matches('\n').to_string()
}

/// Encode pasted text for the remote; wraps with bracketed-paste markers only
/// when the remote enabled bracketed paste mode.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}
