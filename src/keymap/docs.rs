//! Documentation generation from the binding table.

use super::bindings::{BINDINGS, MANUAL_ENTRIES};
use super::matcher::format_keys;
use super::types::{Binding, Group, Lang, Scope};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocRow {
    pub keys: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocGroup {
    pub group: Group,
    pub title: String,
    pub note: Option<String>,
    pub rows: Vec<DocRow>,
}

/// Build help/README docs from `BINDINGS` + `MANUAL_ENTRIES`.
/// Help-scope bindings are excluded because the help popup footer already
/// documents its own scroll/close keys.
pub fn build_docs(lang: Lang) -> Vec<DocGroup> {
    let mut groups = Vec::new();
    for group in Group::ORDER {
        let mut rows = Vec::new();
        for binding in documented_bindings(group) {
            rows.push(DocRow {
                keys: format_keys(binding.keys, binding.keys_override),
                text: match lang {
                    Lang::En => binding.en.to_string(),
                    Lang::Zh => binding.zh.to_string(),
                },
            });
        }
        for entry in MANUAL_ENTRIES.iter().filter(|entry| entry.group == group) {
            let keys = match lang {
                Lang::En => entry.keys,
                Lang::Zh => entry.keys_zh.unwrap_or(entry.keys),
            };
            rows.push(DocRow {
                keys: keys.to_string(),
                text: match lang {
                    Lang::En => entry.en.to_string(),
                    Lang::Zh => entry.zh.to_string(),
                },
            });
        }
        if rows.is_empty() {
            continue;
        }
        groups.push(DocGroup {
            group,
            title: group.title(lang).to_string(),
            note: group.note(lang).map(str::to_string),
            rows,
        });
    }
    groups
}

fn documented_bindings(group: Group) -> impl Iterator<Item = &'static Binding> {
    BINDINGS
        .iter()
        .filter(move |b| b.scope != Scope::Help && b.group == group)
}

/// Flatten docs into display lines used by the help popup.
pub fn docs_to_lines(lang: Lang) -> Vec<String> {
    let mut lines = Vec::new();
    for (idx, group) in build_docs(lang).into_iter().enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        lines.push(format!("── {} ──", group.title));
        if let Some(note) = group.note {
            lines.push(note);
        }
        let key_width = group
            .rows
            .iter()
            .map(|row| row.keys.chars().count())
            .max()
            .unwrap_or(0)
            .min(44);
        for row in group.rows {
            lines.push(format!(
                "  {:<width$}  {}",
                row.keys,
                row.text,
                width = key_width
            ));
        }
    }
    lines
}

/// Markdown table body for README sections (between `<!-- shortcuts:begin -->`
/// and `<!-- shortcuts:end -->`). The `gen-docs` binary writes this block.
pub fn render_markdown(lang: Lang) -> String {
    let mut out = String::new();
    let header = match lang {
        Lang::En => "| Key | Action |\n|---|---|\n",
        Lang::Zh => "| 按键 | 操作 |\n|---|---|\n",
    };
    for group in build_docs(lang) {
        out.push_str(&format!("### {}\n\n", group.title));
        if let Some(note) = group.note {
            out.push_str(&format!("{note}\n\n"));
        }
        out.push_str(header);
        for row in group.rows {
            let keys = row.keys.replace('|', "\\|");
            let text = row.text.replace('|', "\\|");
            out.push_str(&format!("| `{keys}` | {text} |\n"));
        }
        out.push('\n');
    }
    out
}
