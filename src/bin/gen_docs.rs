//! Regenerate the shortcut tables in README.md / README.zh.md from the
//! single-source binding table (`src/keymap/bindings.rs`).
//!
//! Usage:
//!   cargo run --bin gen-docs            # update README files in the repo root
//!   cargo run --bin gen-docs -- <dir>   # update README files in <dir>

use std::fs;
use std::path::{Path, PathBuf};

use rust_ssh::keymap::{render_markdown, Lang};

const BEGIN: &str = "<!-- shortcuts:begin -->";
const END: &str = "<!-- shortcuts:end -->";

fn replace_section(text: &str, markdown: &str) -> Option<String> {
    let start = text.find(BEGIN)?;
    let after_begin = start + BEGIN.len();
    let end_rel = text[after_begin..].find(END)?;
    let end = after_begin + end_rel;
    Some(format!(
        "{}\n{}\n{}",
        &text[..after_begin],
        markdown.trim_end(),
        &text[end..]
    ))
}

fn main() {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut changed = 0usize;
    for (file, lang) in [("README.md", Lang::En), ("README.zh.md", Lang::Zh)] {
        let path = root.join(file);
        let Ok(text) = fs::read_to_string(&path) else {
            eprintln!("skip missing {}", path.display());
            continue;
        };
        let markdown = render_markdown(lang);
        match replace_section(&text, &markdown) {
            Some(updated) if updated != text => {
                fs::write(&path, updated).expect("write README");
                println!("updated {}", path.display());
                changed += 1;
            }
            Some(_) => println!("{} is up to date", path.display()),
            None => eprintln!("markers not found in {}", path.display()),
        }
    }
    if changed == 0 {
        // Nothing to do; exit status is still success.
    }
}

#[allow(dead_code)]
fn _path_is_used(_: &Path) {}
