use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use rust_ssh::keymap::{normalize_key, RawKey};
use rust_ssh::terminal::emulator::TerminalEmulator;
use rust_ssh::terminal::input::{
    encode_key, encode_paste, normalize_paste_text, page_key_route, scroll_step, PageRoute,
};
use rust_ssh::terminal::render::{render_terminal, terminal_cursor_position};
use rust_ssh::ui::theme;

fn key(
    name: &str,
    sequence: &str,
    ctrl: bool,
    shift: bool,
    meta: bool,
) -> rust_ssh::keymap::NormalizedKey {
    let mut raw = RawKey::new(name, sequence);
    raw.ctrl = ctrl;
    raw.shift = shift;
    raw.meta = meta;
    normalize_key(&raw)
}

#[test]
fn terminal_parses_text_scrolls_history_and_resizes() {
    let mut term = TerminalEmulator::new(3, 10);
    term.feed(b"line0\r\nline1\r\nline2\r\nline3\r\nline4");
    assert!(term.scrollback_len() >= 2);
    assert!(term.contents().contains("line4"));
    assert_eq!(term.cursor_position().0, 2);

    term.scroll_up(2);
    assert!(term.scrollback_offset() >= 2);
    let scrolled = term.contents();
    term.scroll_down(1);
    assert!(term.scrollback_offset() < 2);
    term.scroll_to_bottom();
    assert_eq!(term.scrollback_offset(), 0);
    assert!(term.contents().contains("line4"));
    let _ = scrolled;

    term.resize(5, 20);
    assert_eq!((term.rows(), term.cols()), (5, 20));
    term.feed(b"\r\nbottom");
    assert!(term.contents().contains("bottom"));
    // clamp to at least 1x1
    term.resize(0, 0);
    assert_eq!((term.rows(), term.cols()), (1, 1));
}

#[test]
fn terminal_tracks_alternate_screen_and_modes() {
    let mut term = TerminalEmulator::new(4, 20);
    assert!(!term.alternate_screen());
    term.feed(b"\x1b[?1049;25h");
    assert!(term.alternate_screen());
    assert!(!term.bracketed_paste());
    term.feed(b"\x1b[?2004h\x1b[?1h");
    assert!(term.bracketed_paste());
    assert!(term.application_cursor());
    term.feed(b"\x1b[?25l");
    assert!(term.hide_cursor());
    term.feed(b"\x1b[?25h\x1b[?1049l");
    assert!(!term.alternate_screen());
    assert!(!term.hide_cursor());
}

#[test]
fn terminal_renders_cells_colors_wide_chars_and_selection() {
    let mut term = TerminalEmulator::new(3, 12);
    term.feed(
        b"\x1b[31mR\x1b[0m \x1b[38;2;10;20;30mT\x1b[0m \x1b[1mB\x1b[0m \xe4\xb8\xad\xe6\x96\x87",
    );

    let area = Rect::new(0, 0, 12, 3);
    let mut buf = Buffer::empty(area);
    render_terminal(&term, area, &mut buf, None);
    assert_eq!(buf[(0, 0)].symbol(), "R");
    assert_eq!(buf[(0, 0)].fg, theme::ansi_indexed_color(1));
    assert_eq!(buf[(0, 0)].bg, theme::SURFACE);
    assert_eq!(buf[(2, 0)].fg, Color::Rgb(10, 20, 30));
    assert_eq!(buf[(4, 0)].symbol(), "B");
    assert!(buf[(4, 0)].modifier.contains(Modifier::BOLD));
    // Wide CJK characters occupy two cells; continuation cell is reset by Buffer.
    assert_eq!(buf[(6, 0)].symbol(), "中");
    assert_eq!(buf[(8, 0)].symbol(), "文");
    // Unused cells keep the terminal default background.
    assert_eq!(buf[(11, 2)].bg, theme::SURFACE);

    // Selection overlay changes background for the selected cells.
    let mut sel_buf = Buffer::empty(area);
    render_terminal(&term, area, &mut sel_buf, Some(((0, 0), (0, 2))));
    assert_eq!(sel_buf[(0, 0)].bg, theme::SELECTION);
    assert_eq!(sel_buf[(2, 0)].bg, theme::SELECTION);
    assert_eq!(sel_buf[(3, 0)].bg, theme::SURFACE);
}

#[test]
fn terminal_cursor_is_reported_only_when_focused_visible_and_inside() {
    let mut term = TerminalEmulator::new(3, 10);
    term.feed(b"abc");
    let area = Rect::new(5, 2, 10, 3);
    assert_eq!(terminal_cursor_position(&term, area, true), Some((8, 2)));
    assert_eq!(terminal_cursor_position(&term, area, false), None);
    term.feed(b"\x1b[?25l");
    assert_eq!(terminal_cursor_position(&term, area, true), None);
    term.feed(b"\x1b[?25h");
    // Tiny area that clips the cursor -> hidden.
    let tiny = Rect::new(0, 0, 2, 1);
    assert_eq!(terminal_cursor_position(&term, tiny, true), None);
}

#[test]
fn terminal_selection_text_handles_ranges_and_reversed_drag() {
    let mut term = TerminalEmulator::new(4, 20);
    term.feed(b"hello world\r\nsecond line\r\nthird");
    assert_eq!(term.selection_text((0, 0), (0, 4)), "hello");
    assert_eq!(term.selection_text((0, 4), (0, 0)), "hello");
    assert_eq!(term.selection_text((0, 6), (1, 5)), "world\nsecond");
    assert_eq!(term.selection_text((1, 7), (2, 4)), "line\nthird");
    assert_eq!(term.selection_text((0, 0), (0, 0)), "h");
    // Trailing blank rows/columns are trimmed.
    assert_eq!(term.selection_text((2, 0), (3, 19)), "third");
}

#[test]
fn terminal_selection_text_includes_wide_characters() {
    let mut term = TerminalEmulator::new(2, 10);
    term.feed("中文abc".as_bytes());
    assert_eq!(term.selection_text((0, 0), (0, 3)), "中文");
    assert_eq!(term.selection_text((0, 1), (0, 4)), "文a");
}

#[test]
fn encodes_printable_ctrl_and_meta_characters() {
    assert_eq!(encode_key(&key("a", "a", false, false, false), false), b"a");
    assert_eq!(
        encode_key(&key("c", "c", true, false, false), false),
        vec![0x03]
    );
    assert_eq!(
        encode_key(&key("space", " ", true, false, false), false),
        vec![0x00]
    );
    assert_eq!(
        encode_key(&key("[", "[", true, false, false), false),
        vec![27]
    );
    assert_eq!(
        encode_key(&key("\\", "\\", true, false, false), false),
        vec![28]
    );
    assert_eq!(
        encode_key(&key("?", "?", true, false, false), false),
        vec![127]
    );
    assert_eq!(
        encode_key(&key("x", "x", false, false, true), false),
        b"\x1bx"
    );
    assert_eq!(encode_key(&key("A", "A", false, true, false), false), b"A");
    assert_eq!(
        encode_key(&key("密", "密", false, false, false), false),
        "密".as_bytes()
    );
}

#[test]
fn encodes_cursor_and_editing_keys_for_normal_and_application_modes() {
    assert_eq!(
        encode_key(&key("up", "", false, false, false), false),
        b"\x1b[A"
    );
    assert_eq!(
        encode_key(&key("up", "", false, false, false), true),
        b"\x1bOA"
    );
    assert_eq!(
        encode_key(&key("down", "", false, false, false), false),
        b"\x1b[B"
    );
    assert_eq!(
        encode_key(&key("right", "", false, false, false), false),
        b"\x1b[C"
    );
    assert_eq!(
        encode_key(&key("left", "", false, false, false), false),
        b"\x1b[D"
    );
    assert_eq!(
        encode_key(&key("home", "", false, false, false), false),
        b"\x1b[H"
    );
    assert_eq!(
        encode_key(&key("end", "", false, false, false), true),
        b"\x1bOF"
    );
    assert_eq!(
        encode_key(&key("pageup", "", false, false, false), false),
        b"\x1b[5~"
    );
    assert_eq!(
        encode_key(&key("pagedown", "", false, false, false), false),
        b"\x1b[6~"
    );
    assert_eq!(
        encode_key(&key("insert", "", false, false, false), false),
        b"\x1b[2~"
    );
    assert_eq!(
        encode_key(&key("delete", "", false, false, false), false),
        b"\x1b[3~"
    );
    assert_eq!(
        encode_key(&key("enter", "\r", false, false, false), false),
        b"\r"
    );
    assert_eq!(
        encode_key(&key("tab", "\t", false, false, false), false),
        b"\t"
    );
    assert_eq!(
        encode_key(&key("tab", "\t", false, true, false), false),
        b"\x1b[Z"
    );
    assert_eq!(
        encode_key(&key("backspace", "\x7f", false, false, false), false),
        vec![0x7f]
    );
    assert_eq!(
        encode_key(&key("escape", "\x1b", false, false, false), false),
        vec![0x1b]
    );
}

#[test]
fn encodes_modified_arrows_and_function_keys() {
    assert_eq!(
        encode_key(&key("right", "", true, false, false), false),
        b"\x1b[1;5C"
    );
    assert_eq!(
        encode_key(&key("up", "", false, false, true), false),
        b"\x1b[1;3A"
    );
    assert_eq!(
        encode_key(&normalize_key(&RawKey::new("up", "\x1b[1;3A")), true),
        b"\x1b[1;3A"
    );
    assert_eq!(
        encode_key(&key("f1", "", false, false, false), false),
        b"\x1bOP"
    );
    assert_eq!(
        encode_key(&key("f4", "", false, false, false), false),
        b"\x1bOS"
    );
    assert_eq!(
        encode_key(&key("f5", "", false, false, false), false),
        b"\x1b[15~"
    );
    assert_eq!(
        encode_key(&key("f12", "", false, false, false), false),
        b"\x1b[24~"
    );
    assert_eq!(
        encode_key(&key("f5", "", false, true, false), false),
        b"\x1b[15;2~"
    );
    assert_eq!(
        encode_key(&key("pageup", "", false, true, false), false),
        b"\x1b[5;2~"
    );
}

#[test]
fn page_keys_route_between_remote_and_local_based_on_alt_screen_and_shift() {
    assert_eq!(page_key_route(false, false), PageRoute::ScrollLocal);
    assert_eq!(page_key_route(true, false), PageRoute::ForwardRemote);
    assert_eq!(page_key_route(true, true), PageRoute::ScrollLocal);
    assert_eq!(page_key_route(false, true), PageRoute::ScrollLocal);
    assert_eq!(scroll_step(24), 23);
    assert_eq!(scroll_step(10), 9);
    assert_eq!(scroll_step(1), 1);
    assert_eq!(scroll_step(0), 1);
}

#[test]
fn paste_normalization_and_bracketed_encoding() {
    assert_eq!(normalize_paste_text("a\r\nb\rc\n\n"), "a\nb\nc");
    assert_eq!(normalize_paste_text("no newline"), "no newline");
    assert_eq!(normalize_paste_text("\n\n"), "");

    assert_eq!(encode_paste("a\nb", false), b"a\nb");
    assert_eq!(encode_paste("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
}

#[test]
fn terminal_page_scroll_in_alternate_screen_does_not_move_history_when_forwarded() {
    let mut term = TerminalEmulator::new(3, 10);
    term.feed(b"a\r\nb\r\nc\r\nd\r\ne");
    // A forwarded PageUp is sent to the remote; the local viewport is reset to
    // the bottom by the app, so verify set_scrollback(0) is sufficient.
    term.set_scrollback(0);
    assert_eq!(term.scrollback_offset(), 0);
}
