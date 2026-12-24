use std::fs;

use rust_ssh::keymap::{render_markdown, Lang};

const BEGIN: &str = "<!-- shortcuts:begin -->";
const END: &str = "<!-- shortcuts:end -->";

fn section(text: &str) -> &str {
    let start = text.find(BEGIN).expect("begin marker") + BEGIN.len();
    let end = text[start..].find(END).expect("end marker") + start;
    text[start..end].trim()
}

#[test]
fn readme_shortcut_tables_match_generated_docs() {
    let root = env!("CARGO_MANIFEST_DIR");
    let en = fs::read_to_string(format!("{root}/README.md")).unwrap();
    let zh = fs::read_to_string(format!("{root}/README.zh.md")).unwrap();
    assert_eq!(section(&en), render_markdown(Lang::En).trim());
    assert_eq!(section(&zh), render_markdown(Lang::Zh).trim());
}

#[test]
fn readmes_document_usage_security_and_known_limitations() {
    let root = env!("CARGO_MANIFEST_DIR");
    let en = fs::read_to_string(format!("{root}/README.md")).unwrap();
    for needle in [
        "rust-ssh.exe",
        "--log-level",
        "RUST_SSH_LOG_IO",
        "~/.rust-ssh",
        "~/.ssh-cli",
        "known_hosts.json",
        "Known limitations",
        "upload",
        "download",
        "mkdir",
        "rm",
        "mv",
        "cd",
        "refresh",
        "hidden",
    ] {
        assert!(en.contains(needle), "README.md missing {needle}");
    }
    let zh = fs::read_to_string(format!("{root}/README.zh.md")).unwrap();
    for needle in [
        "rust-ssh.exe",
        "已知限制",
        "~/.rust-ssh",
        "~/.ssh-cli",
        "SFTP 命令说明",
    ] {
        assert!(zh.contains(needle), "README.zh.md missing {needle}");
    }
}
