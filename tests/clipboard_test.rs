use std::sync::Mutex;

use rust_ssh::app::clipboard::{
    copy_to_clipboard, get_visible_selection_text, handle_read_outcome, normalize_paste_bytes,
    normalize_paste_str, ClipboardOps, ReadOutcome, SelectionFragment, SystemClipboard,
};
use rust_ssh::types::{StatusKind, StatusMessage};

fn fragment(visible: bool, ancestors: &[bool], text: &str) -> SelectionFragment {
    SelectionFragment::new(visible, ancestors, text)
}

#[test]
fn hidden_fragment_or_hidden_ancestor_is_invisible() {
    assert!(!fragment(true, &[false], "x").is_visible_in_scene());
    assert!(fragment(true, &[true, true], "x").is_visible_in_scene());
    assert!(!fragment(false, &[], "x").is_visible_in_scene());
}

#[test]
fn drops_fragments_hidden_by_tab_switch_from_copied_text() {
    let mut selection = vec![
        fragment(false, &[true], "e, reproducible, and "),
        fragment(true, &[], "mysql84-community-release-el7-2.noarch.rpm"),
    ];
    let text = get_visible_selection_text(&mut selection);
    assert_eq!(text, "mysql84-community-release-el7-2.noarch.rpm");
    assert_eq!(selection.len(), 1);
    assert!(selection[0].is_visible_in_scene());
}

#[test]
fn visible_selection_joins_fragments_in_order() {
    let mut selection = vec![
        fragment(true, &[true], "hello "),
        fragment(true, &[], "世界"),
    ];
    assert_eq!(get_visible_selection_text(&mut selection), "hello 世界");
    assert_eq!(get_visible_selection_text(&mut vec![]), "");
}

#[test]
fn normalises_crlf_and_strips_trailing_newlines() {
    assert_eq!(normalize_paste_bytes(b"a\r\nb\rc\n\n"), "a\nb\nc");
    assert_eq!(normalize_paste_str("a\r\nb\rc\n\n"), "a\nb\nc");
    assert_eq!(normalize_paste_bytes(b"\xffok"), "�ok");
    assert_eq!(normalize_paste_bytes(b""), "");
}

struct FakeClipboard {
    write_result: Result<(), String>,
    read_outcome: ReadOutcome,
    writes: Mutex<Vec<String>>,
    reads: Mutex<usize>,
}

impl FakeClipboard {
    fn new(write_result: Result<(), String>, read_outcome: ReadOutcome) -> Self {
        Self {
            write_result,
            read_outcome,
            writes: Mutex::new(Vec::new()),
            reads: Mutex::new(0),
        }
    }
}

impl ClipboardOps for FakeClipboard {
    fn write_text(&self, text: &str) -> Result<(), String> {
        self.writes.lock().unwrap().push(text.to_string());
        self.write_result.clone()
    }

    fn read(&self) -> ReadOutcome {
        *self.reads.lock().unwrap() += 1;
        self.read_outcome.clone()
    }
}

#[test]
fn reports_successful_and_failed_copy_without_touching_clipboard_for_empty_text() {
    let ok = FakeClipboard::new(Ok(()), ReadOutcome::Empty);
    assert_eq!(
        copy_to_clipboard(&ok, "hello"),
        Some(StatusMessage::new(
            "Copied to clipboard",
            StatusKind::Success
        ))
    );
    assert_eq!(ok.writes.lock().unwrap().as_slice(), &["hello"]);

    let failing = FakeClipboard::new(Err("busy".to_string()), ReadOutcome::Empty);
    assert_eq!(
        copy_to_clipboard(&failing, "hello"),
        Some(StatusMessage::new("Copy failed", StatusKind::Error))
    );
    assert_eq!(failing.writes.lock().unwrap().len(), 1);

    let untouched = FakeClipboard::new(Ok(()), ReadOutcome::Empty);
    assert_eq!(copy_to_clipboard(&untouched, ""), None);
    assert!(untouched.writes.lock().unwrap().is_empty());
}

#[test]
fn read_outcomes_map_to_text_or_documented_status_messages() {
    let (text, status) = handle_read_outcome(ReadOutcome::Text("a\r\nb\n".to_string()));
    assert_eq!(text.as_deref(), Some("a\nb"));
    assert_eq!(status, None);

    let (text, status) = handle_read_outcome(ReadOutcome::Text("\n\n".to_string()));
    assert_eq!(text, None);
    assert_eq!(
        status,
        Some(StatusMessage::new(
            "Clipboard is empty",
            StatusKind::Warning
        ))
    );

    for (outcome, expected_text, expected_kind) in [
        (
            ReadOutcome::Empty,
            "Clipboard is empty",
            StatusKind::Warning,
        ),
        (
            ReadOutcome::Unsupported,
            "Clipboard unsupported",
            StatusKind::Error,
        ),
        (
            ReadOutcome::TimedOut,
            "Clipboard read timed out",
            StatusKind::Error,
        ),
        (
            ReadOutcome::Failed,
            "Clipboard read failed",
            StatusKind::Error,
        ),
    ] {
        let (text, status) = handle_read_outcome(outcome);
        assert_eq!(text, None);
        assert_eq!(
            status,
            Some(StatusMessage::new(expected_text, expected_kind))
        );
    }
}

#[test]
fn fake_clipboard_reads_are_counted() {
    let fake = FakeClipboard::new(Ok(()), ReadOutcome::Text("x".to_string()));
    let (text, _) = handle_read_outcome(fake.read());
    assert_eq!(text.as_deref(), Some("x"));
    assert_eq!(*fake.reads.lock().unwrap(), 1);
    // The real OS clipboard type is constructible (operations may fail in
    // headless CI, which maps to a readable status message).
    let _system = SystemClipboard::new();
}
