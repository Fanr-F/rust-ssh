//! Keyboard model: types, normalization/matching, the binding table, docs.
//! Runtime `when` context, action ids and the binding table live here.

pub mod bindings;
pub mod docs;
pub mod matcher;
pub mod types;

pub use bindings::{find_binding, BINDINGS, MANUAL_ENTRIES};
pub use docs::{build_docs, docs_to_lines, render_markdown, DocGroup, DocRow};
pub use matcher::{format_keys, format_pattern, matches_key, matches_pattern, normalize_key};
pub use types::{
    binding_shortcut, ActionId, Binding, FocusZone, Group, KeyContext, KeyPattern, Lang,
    ManualEntry, NormalizedKey, RawKey, Scope, TabKind,
};

use Scope::{Confirm, Global, Help, Sftp, Sidebar, System, Terminal};

/// Scopes consulted for a key event, in priority order.
///
/// Help overlays any other modal so F1 can open/close help even while a form
/// or confirmation is active; closing help returns to the modal underneath.
pub fn scopes_for_context(ctx: &KeyContext) -> &'static [Scope] {
    const CONFIRM_SCOPES: &[Scope] = &[System, Confirm];
    const HELP_SCOPES: &[Scope] = &[System, Help];
    const FORM_SCOPES: &[Scope] = &[System, crate::keymap::Scope::Form];
    const SIDEBAR_SCOPES: &[Scope] = &[System, Global, Sidebar];
    const TERMINAL_SCOPES: &[Scope] = &[System, Global, Terminal];
    const SFTP_SCOPES: &[Scope] = &[System, Global, Sftp];

    if ctx.help_open {
        HELP_SCOPES
    } else if ctx.confirm_open {
        CONFIRM_SCOPES
    } else if ctx.form_open {
        FORM_SCOPES
    } else {
        match ctx.focus {
            FocusZone::Sidebar => SIDEBAR_SCOPES,
            FocusZone::Terminal => TERMINAL_SCOPES,
            FocusZone::Sftp => SFTP_SCOPES,
        }
    }
}

/// Find the binding that should handle this key, walking scopes in priority
/// order. Returns `(scope, binding)`.
pub fn resolve_key<'a>(key: &NormalizedKey, ctx: &KeyContext) -> Option<(Scope, &'a Binding)>
where
    'static: 'a,
{
    for &scope in scopes_for_context(ctx) {
        if let Some(binding) = find_binding(scope, key, ctx) {
            return Some((scope, binding));
        }
    }
    None
}

/// Convert a crossterm key event into the pure `RawKey` model.
pub fn raw_key_from_crossterm(event: &crossterm::event::KeyEvent) -> RawKey {
    use crossterm::event::{KeyCode, KeyModifiers};
    let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
    let shift = event.modifiers.contains(KeyModifiers::SHIFT);
    let meta = event.modifiers.contains(KeyModifiers::ALT);
    let (name, sequence) = match event.code {
        KeyCode::Char(c) => {
            // Letters are matched case-insensitively by name; Shift is carried
            // separately, while `sequence` preserves the typed character.
            let name = if c.is_ascii_alphabetic() {
                c.to_ascii_lowercase().to_string()
            } else {
                c.to_string()
            };
            let sequence = if ctrl && c.is_ascii_alphabetic() {
                // Some terminals deliver Ctrl+A as 'a' with CONTROL; the
                // sequence is not used for Ctrl combos.
                c.to_ascii_lowercase().to_string()
            } else {
                c.to_string()
            };
            (name, sequence)
        }
        KeyCode::Enter => ("enter".to_string(), "\r".to_string()),
        KeyCode::Tab => ("tab".to_string(), "\t".to_string()),
        KeyCode::BackTab => ("tab".to_string(), "\t".to_string()),
        KeyCode::Backspace => ("backspace".to_string(), "\x7f".to_string()),
        KeyCode::Esc => ("escape".to_string(), "\x1b".to_string()),
        KeyCode::Up => ("up".to_string(), "\x1b[A".to_string()),
        KeyCode::Down => ("down".to_string(), "\x1b[B".to_string()),
        KeyCode::Right => ("right".to_string(), "\x1b[C".to_string()),
        KeyCode::Left => ("left".to_string(), "\x1b[D".to_string()),
        KeyCode::Home => ("home".to_string(), "\x1b[H".to_string()),
        KeyCode::End => ("end".to_string(), "\x1b[F".to_string()),
        KeyCode::PageUp => ("pageup".to_string(), "\x1b[5~".to_string()),
        KeyCode::PageDown => ("pagedown".to_string(), "\x1b[6~".to_string()),
        KeyCode::Insert => ("insert".to_string(), "\x1b[2~".to_string()),
        KeyCode::Delete => ("delete".to_string(), "\x1b[3~".to_string()),
        KeyCode::F(n) => (format!("f{n}"), format!("\x1b[{}~", 10 + n)),
        KeyCode::Null => ("space".to_string(), "\0".to_string()),
        KeyCode::CapsLock
        | KeyCode::ScrollLock
        | KeyCode::NumLock
        | KeyCode::PrintScreen
        | KeyCode::Pause
        | KeyCode::Menu
        | KeyCode::KeypadBegin
        | KeyCode::Media(_)
        | KeyCode::Modifier(_) => (String::new(), String::new()),
    };

    // BackTab carries SHIFT in crossterm but some terminals omit it.
    let shift = shift || matches!(event.code, KeyCode::BackTab);
    RawKey {
        name,
        sequence,
        ctrl,
        shift,
        meta,
        option: false,
    }
}
