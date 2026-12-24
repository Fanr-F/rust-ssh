//! Key normalization and pattern matching, including xterm Alt+arrow escape
//! sequences that some terminals deliver without a modifier flag.

use super::types::{KeyPattern, NormalizedKey, RawKey};

const ALT_SEQUENCE_UP: &str = "\x1b[1;3A";
const ALT_SEQUENCE_DOWN: &str = "\x1b[1;3B";
const ALT_SEQUENCE_RIGHT: &str = "\x1b[1;3C";
const ALT_SEQUENCE_LEFT: &str = "\x1b[1;3D";

fn alt_sequence_name(sequence: &str) -> Option<&'static str> {
    match sequence {
        ALT_SEQUENCE_UP => Some("up"),
        ALT_SEQUENCE_DOWN => Some("down"),
        ALT_SEQUENCE_RIGHT => Some("right"),
        ALT_SEQUENCE_LEFT => Some("left"),
        _ => None,
    }
}

/// Normalize a raw frontend key event.
pub fn normalize_key(key: &RawKey) -> NormalizedKey {
    let sequence = key.sequence.clone();
    let meta = key.meta || key.option;

    if !meta {
        if let Some(alt_name) = alt_sequence_name(&sequence) {
            return NormalizedKey {
                name: alt_name.to_string(),
                ctrl: false,
                shift: false,
                meta: true,
                sequence,
                printable: false,
            };
        }
    }

    let mut chars = sequence.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    };
    let printable = !key.ctrl && !meta && single.is_some_and(|c| c >= ' ');

    NormalizedKey {
        name: key.name.clone(),
        ctrl: key.ctrl,
        shift: key.shift,
        meta,
        sequence,
        printable,
    }
}

/// Match a key against a pattern. Only declared modifiers are compared.
pub fn matches_pattern(key: &NormalizedKey, pattern: &KeyPattern) -> bool {
    if pattern.any {
        return true;
    }
    if let Some(name) = pattern.name {
        if name != key.name {
            return false;
        }
    }
    if let Some(ctrl) = pattern.ctrl {
        if ctrl != key.ctrl {
            return false;
        }
    }
    if let Some(shift) = pattern.shift {
        if shift != key.shift {
            return false;
        }
    }
    if let Some(meta) = pattern.meta {
        if meta != key.meta {
            return false;
        }
    }
    true
}

/// Match any of the equivalent patterns in a binding.
pub fn matches_key(key: &NormalizedKey, patterns: &[KeyPattern]) -> bool {
    patterns.iter().any(|p| matches_pattern(key, p))
}

fn key_label(name: &str) -> String {
    match name {
        "tab" => "Tab".to_string(),
        "escape" | "esc" => "Esc".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "space" => "Space".to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "insert" => "Insert".to_string(),
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => ch.to_uppercase().collect(),
                (Some(first), _) => {
                    let mut s: String = first.to_uppercase().collect();
                    s.push_str(&other[first.len_utf8()..]);
                    s
                }
                (None, _) => String::new(),
            }
        }
    }
}

pub fn format_pattern(pattern: &KeyPattern) -> String {
    if pattern.any {
        return "Any key".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if pattern.ctrl == Some(true) {
        parts.push("Ctrl".to_string());
    }
    if pattern.shift == Some(true) {
        parts.push("Shift".to_string());
    }
    if pattern.meta == Some(true) {
        parts.push("Alt".to_string());
    }
    parts.push(key_label(pattern.name.unwrap_or("")));
    parts.join("+")
}

/// Format binding keys for docs/help, deduplicating equivalent patterns such
/// as `enter` / `return` and preferring an explicit override.
pub fn format_keys(patterns: &[KeyPattern], override_text: Option<&str>) -> String {
    if let Some(text) = override_text {
        return text.to_string();
    }
    let mut seen: Vec<String> = Vec::new();
    for pattern in patterns {
        let label = format_pattern(pattern);
        if !seen.contains(&label) {
            seen.push(label);
        }
    }
    seen.join(" / ")
}
