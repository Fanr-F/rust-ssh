mod common;

use common::FakeClipboard;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::Terminal;

use rust_ssh::app::App;
use rust_ssh::keymap::{normalize_key, RawKey};
use rust_ssh::ssh::types::SshConnectionState;
use rust_ssh::terminal::emulator::TerminalEmulator;
use rust_ssh::types::{AuthType, ConnectionConfig, StatusKind, StatusMessage};
use rust_ssh::ui::confirm_dialog::{render_confirm_dialog, ConfirmRequest};
use rust_ssh::ui::connection_form::{render_form_to_buffer, FormFocus, FormModal};
use rust_ssh::ui::help_popup::{
    clamp_popup_position, clamp_popup_position_pixels, draw_help_popup, help_popup_rect, HelpState,
};
use rust_ssh::ui::sftp_view::draw_sftp_view;
use rust_ssh::ui::sidebar::{draw_sidebar, ensure_item_visible};
use rust_ssh::ui::status_bar::draw_status_bar;
use rust_ssh::ui::tab_bar::{draw_tab_bar, TabBarItem};
use rust_ssh::ui::terminal_panel::{
    draw_error_panel, draw_idle_panel, draw_terminal_panel, TerminalPanelParams,
};
use rust_ssh::ui::theme;
use rust_ssh::ui::toolbar::{draw_toolbar, ToolbarAction};

fn buffer_text(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    out
}

fn connection(id: &str, name: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig::new(id, name, "example.com", 22, "root", AuthType::Key);
    c.private_key_path = Some("~/.ssh/id_ed25519".to_string());
    c
}

#[test]
fn app_initial_render_shows_toolbar_sidebar_idle_and_status() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(
        vec![connection("c1", "Prod"), connection("c2", "Staging")],
        clipboard,
    );
    let backend = TestBackend::new(110, 28);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let text = buffer_text(terminal.backend().buffer());

    for hint in [
        "new[A]",
        "edit[E]",
        "connect[Enter]",
        "delete[Delete]",
        "quit[Ctrl+Q]",
        "help[F1]",
    ] {
        assert!(text.contains(hint), "toolbar hint {hint} missing:\n{text}");
    }
    assert!(text.contains("Connections"));
    assert!(text.contains("Prod"));
    assert!(text.contains("Staging"));
    assert!(text.contains("root@example.com:22"));
    assert!(text.contains("Select a connection to begin"));
    assert!(text.contains("Ready"));
    assert!(text.contains("No open tabs"));
}

#[test]
fn sidebar_marks_live_connections_and_highlights_selection() {
    let conns = vec![connection("c1", "one"), connection("c2", "two")];
    let live = ["c1".to_string()].into_iter().collect();
    let area = Rect::new(0, 0, 32, 10);
    let mut buf = Buffer::empty(area);
    let mut scroll = 0usize;
    draw_sidebar(area, &mut buf, &conns, 1, &live, true, &mut scroll);
    let text = buffer_text(&buf);
    assert!(text.contains("● one"), "{text}");
    assert!(text.contains("○ two"), "{text}");
    // Selected second item's name row has the selection background.
    let selected_row = 1 + 1 + 2; // border + first item's two rows
    let cell = buf.cell((2, selected_row)).unwrap();
    assert_eq!(cell.bg, theme::SURFACE_ACTIVE);
    // Focused border uses the active border colour.
    assert_eq!(buf.cell((0, 0)).unwrap().fg, theme::BORDER_ACTIVE);
}

#[test]
fn sidebar_scrolls_to_keep_selection_visible() {
    let conns: Vec<ConnectionConfig> = (0..10)
        .map(|i| connection(&format!("c{i}"), &format!("conn-{i}")))
        .collect();
    let live = Default::default();
    let area = Rect::new(0, 0, 30, 7); // inner height 5 -> 2 visible items
    let mut buf = Buffer::empty(area);
    let mut scroll = 0usize;
    ensure_item_visible(area, 6, conns.len(), &mut scroll);
    draw_sidebar(area, &mut buf, &conns, 6, &live, false, &mut scroll);
    assert_eq!(scroll, 5);
    let text = buffer_text(&buf);
    assert!(text.contains("conn-5"));
    assert!(text.contains("conn-6"));
    assert!(!text.contains("conn-0"));
}

#[test]
fn sidebar_empty_state_shows_add_hint() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 30, 6));
    let mut scroll = 3usize;
    draw_sidebar(
        Rect::new(0, 0, 30, 6),
        &mut buf,
        &[],
        0,
        &Default::default(),
        false,
        &mut scroll,
    );
    let text = buffer_text(&buf);
    assert!(text.contains("No connections"));
    assert!(text.contains("Press A to add"));
    assert_eq!(scroll, 0);
}

#[test]
fn status_bar_uses_semantic_colors_per_kind() {
    for (kind, expected) in [
        (StatusKind::Info, theme::CYAN),
        (StatusKind::Success, theme::GREEN),
        (StatusKind::Warning, theme::YELLOW),
        (StatusKind::Error, theme::RED),
    ] {
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 1));
        draw_status_bar(
            Rect::new(0, 0, 40, 1),
            &mut buf,
            &StatusMessage::new("hello", kind),
        );
        let cell = buf.cell((1, 0)).unwrap();
        assert_eq!(cell.symbol(), "h");
        assert_eq!(cell.fg, expected, "kind {kind:?}");
        assert_eq!(cell.bg, theme::STATUS_BG);
    }
}

#[test]
fn status_bar_truncates_long_messages_without_overflow() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 1));
    draw_status_bar(
        Rect::new(0, 0, 12, 1),
        &mut buf,
        &StatusMessage::new("a very long status that cannot fit", StatusKind::Info),
    );
    let text = buffer_text(&buf);
    assert!(text.contains('…'));
    assert_eq!(text.trim_end().chars().count(), 12);
}

#[test]
fn toolbar_returns_click_rectangles_in_order_and_focus_hint() {
    let area = Rect::new(0, 0, 120, 1);
    let mut buf = Buffer::empty(area);
    let hits = draw_toolbar(area, &mut buf, Some(rust_ssh::keymap::FocusZone::Terminal));
    let actions: Vec<ToolbarAction> = hits.iter().map(|h| h.action).collect();
    assert_eq!(
        actions,
        vec![
            ToolbarAction::New,
            ToolbarAction::Edit,
            ToolbarAction::Connect,
            ToolbarAction::Delete,
            ToolbarAction::Quit,
            ToolbarAction::Help
        ]
    );
    let text = buffer_text(&buf);
    assert!(text.contains("terminal"));
    assert!(text.contains("sidebar"));
    // Hints are non-overlapping and inside the bar.
    for pair in hits.windows(2) {
        assert!(pair[0].rect.right() <= pair[1].rect.x);
    }
    assert!(hits.iter().all(|h| h.rect.right() <= area.right()));
}

#[test]
fn tab_bar_draws_titles_and_returns_hit_rects() {
    let area = Rect::new(0, 0, 70, 1);
    let mut buf = Buffer::empty(area);
    let tabs = vec![
        TabBarItem {
            id: "a".to_string(),
            title: "SSH: root@one".to_string(),
        },
        TabBarItem {
            id: "b".to_string(),
            title: "⇄ SFTP: root@two".to_string(),
        },
    ];
    let hits = draw_tab_bar(area, &mut buf, &tabs, Some("b"));
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, "a");
    assert_eq!(hits[1].0, "b");
    let text = buffer_text(&buf);
    assert!(text.contains("SSH: root@one"));
    assert!(text.contains("⇄ SFTP: root@two"));
    // Active tab uses the elevated background.
    let active_rect = hits[1].1;
    let cell = buf.cell((active_rect.x + 2, active_rect.y)).unwrap();
    assert_eq!(cell.bg, theme::SURFACE_ACTIVE);
    // Inactive tab keeps the app background.
    let inactive_rect = hits[0].1;
    let cell = buf.cell((inactive_rect.x + 2, inactive_rect.y)).unwrap();
    assert_eq!(cell.bg, theme::BG);
}

#[test]
fn tab_bar_with_no_tabs_shows_placeholder() {
    let area = Rect::new(0, 0, 40, 1);
    let mut buf = Buffer::empty(area);
    let hits = draw_tab_bar(area, &mut buf, &[], None);
    assert!(hits.is_empty());
    assert!(buffer_text(&buf).contains("No open tabs"));
}

#[test]
fn terminal_panel_renders_connecting_disconnected_idle_and_error_states() {
    let area = Rect::new(0, 0, 40, 8);
    let mut buf = Buffer::empty(area);
    let layout = draw_terminal_panel(
        area,
        &mut buf,
        TerminalPanelParams {
            state: SshConnectionState::Connecting,
            host: "example.com",
            error: None,
            emulator: None,
            selection: None,
            focused: true,
        },
    );
    let text = buffer_text(&buf);
    assert!(text.contains("Connecting to example.com…"), "{text}");
    assert_eq!(layout.cursor, None);
    assert!(layout.inner.width > 0);

    let mut buf = Buffer::empty(area);
    draw_terminal_panel(
        area,
        &mut buf,
        TerminalPanelParams {
            state: SshConnectionState::Disconnected,
            host: "example.com",
            error: None,
            emulator: None,
            selection: None,
            focused: false,
        },
    );
    assert!(buffer_text(&buf).contains("Connection closed"));

    let mut buf = Buffer::empty(area);
    draw_idle_panel(area, &mut buf, None, false);
    assert!(buffer_text(&buf).contains("Select a connection to begin"));

    let mut buf = Buffer::empty(area);
    draw_idle_panel(area, &mut buf, Some("timed out"), true);
    let text = buffer_text(&buf);
    assert!(text.contains("Connection failed: timed out"), "{text}");

    let mut buf = Buffer::empty(area);
    draw_error_panel(area, &mut buf, "boom", true);
    assert!(buffer_text(&buf).contains("Error: boom"));
}

#[test]
fn terminal_panel_renders_emulator_output_and_cursor_when_focused() {
    let mut emulator = TerminalEmulator::new(5, 30);
    emulator.feed(b"hello terminal");
    let area = Rect::new(0, 0, 34, 8);
    let mut buf = Buffer::empty(area);
    let layout = draw_terminal_panel(
        area,
        &mut buf,
        TerminalPanelParams {
            state: SshConnectionState::Connected,
            host: "example.com",
            error: None,
            emulator: Some(&emulator),
            selection: Some(((0, 0), (0, 4))),
            focused: true,
        },
    );
    let text = buffer_text(&buf);
    assert!(text.contains("hello terminal"), "{text}");
    assert!(layout.cursor.is_some());
    let (cx, cy) = layout.cursor.unwrap();
    assert_eq!(cy, layout.inner.y);
    assert_eq!(cx, layout.inner.x + 14);
    // Selection overlay applied to first five cells.
    let cell = buf.cell((layout.inner.x, layout.inner.y)).unwrap();
    assert_eq!(cell.bg, theme::SELECTION);

    // Unfocused tabs hide the cursor.
    let mut buf = Buffer::empty(area);
    let layout = draw_terminal_panel(
        area,
        &mut buf,
        TerminalPanelParams {
            state: SshConnectionState::Connected,
            host: "example.com",
            error: None,
            emulator: Some(&emulator),
            selection: None,
            focused: false,
        },
    );
    assert_eq!(layout.cursor, None);
}

#[test]
fn confirm_dialog_defaults_to_safe_cancel_focus() {
    let area = Rect::new(0, 0, 80, 24);
    let request = ConfirmRequest::new(
        "Delete connection",
        "Delete \"Prod\"? This cannot be undone.",
    )
    .confirm_label("Delete")
    .danger(true);

    let mut buf = Buffer::empty(area);
    let hits = render_confirm_dialog(&mut buf, area, &request, 0);
    let text = buffer_text(&buf);
    assert!(text.contains("Delete connection"), "{text}");
    assert!(text.contains("Delete \"Prod\"?"), "{text}");
    assert!(text.contains("Cancel"));
    assert!(text.contains("Delete"));
    assert!(hits.cancel_button.width > 0);
    assert!(hits.confirm_button.width > 0);
    assert!(hits.cancel_button.x < hits.confirm_button.x);
    // Cancel focused by default.
    assert_eq!(
        buf.cell((hits.cancel_button.x, hits.cancel_button.y))
            .unwrap()
            .bg,
        theme::BORDER_ACTIVE
    );
    assert_ne!(
        buf.cell((hits.confirm_button.x, hits.confirm_button.y))
            .unwrap()
            .bg,
        theme::BORDER_ACTIVE
    );

    let mut buf = Buffer::empty(area);
    let hits = render_confirm_dialog(&mut buf, area, &request, 1);
    assert_eq!(
        buf.cell((hits.confirm_button.x, hits.confirm_button.y))
            .unwrap()
            .bg,
        theme::BORDER_ACTIVE
    );
    assert_ne!(
        buf.cell((hits.cancel_button.x, hits.cancel_button.y))
            .unwrap()
            .bg,
        theme::BORDER_ACTIVE
    );
}

#[test]
fn help_popup_geometry_clamps_reference_percentages_and_pixels() {
    assert_eq!(clamp_popup_position(80, 90), (50, 20));
    assert_eq!(clamp_popup_position(-10, -5), (0, 0));
    assert_eq!(clamp_popup_position(25, 10), (25, 10));
    assert_eq!(clamp_popup_position(60, 5), (50, 5));
    assert_eq!(clamp_popup_position(10, 40), (10, 20));

    assert_eq!(
        clamp_popup_position_pixels(100, 30, 50, 24, 80, 40),
        (50, 6)
    );
    assert_eq!(clamp_popup_position_pixels(100, 30, 50, 24, -5, -2), (0, 0));
    let screen = Rect::new(0, 0, 100, 30);
    let rect = help_popup_rect(screen, Some((999, 999)));
    assert_eq!(rect.right(), 100);
    assert_eq!(rect.bottom(), 30);
    assert!(rect.width >= 50);
    assert!(rect.height >= 24);
}

#[test]
fn help_popup_renders_generated_docs_and_scrolls() {
    let screen = Rect::new(0, 0, 100, 30);
    let mut state = HelpState::new(rust_ssh::keymap::Lang::En);
    let mut buf = Buffer::empty(screen);
    let rect = draw_help_popup(screen, &mut buf, &mut state);
    assert!(rect.width >= 40);
    assert!(rect.height >= 20);
    let text = buffer_text(&buf);
    assert!(text.contains("Help"), "{text}");
    assert!(text.contains("General"), "{text}");
    assert!(text.contains("Quit application"), "{text}");
    assert!(state.max_scroll > 0);
    let before = state.scroll;
    state.scroll_down(5);
    assert_eq!(state.scroll, before + 5);
    let mut buf = Buffer::empty(screen);
    draw_help_popup(screen, &mut buf, &mut state);
    let scrolled = buffer_text(&buf);
    assert_ne!(text, scrolled);
    state.scroll_down(100_000);
    assert_eq!(state.scroll, state.max_scroll);
    state.scroll_up(1_000_000);
    assert_eq!(state.scroll, 0);

    // Dragging moves the popup but clamps it inside the screen.
    let current = help_popup_rect(screen, state.position);
    state.drag_to(screen, current, 500, 500);
    let moved = help_popup_rect(screen, state.position);
    assert_eq!(moved.right(), screen.right());
    assert_eq!(moved.bottom(), screen.bottom());
    state.drag_to(screen, moved, -9999, -9999);
    let moved_back = help_popup_rect(screen, state.position);
    assert_eq!(moved_back.x, 0);
    assert_eq!(moved_back.y, 0);
}

#[test]
fn help_popup_reaches_sftp_command_documentation() {
    let screen = Rect::new(0, 0, 110, 34);
    let mut state = HelpState::new(rust_ssh::keymap::Lang::En);
    let mut buf = Buffer::empty(screen);
    draw_help_popup(screen, &mut buf, &mut state);
    // Render the last page and verify manual entries are present.
    let all = state.lines.join("\n");
    assert!(all.contains("upload <src> [dest]"), "{all}");
    assert!(all.contains("hidden [on|off]"), "{all}");
    assert!(all.contains("Hold eye icon"), "{all}");
    state.scroll_down(1_000_000);
    let mut buf = Buffer::empty(screen);
    draw_help_popup(screen, &mut buf, &mut state);
    let text = buffer_text(&buf);
    assert!(text.contains("Hold eye icon"), "{text}");
    assert!(text.contains("Mouse"), "{text}");
}

#[test]
fn connection_form_renders_all_fields_and_buttons_for_new_and_edit() {
    let area = Rect::new(0, 0, 100, 32);
    let mut form = FormModal::new(None);
    let (buf, hits) = render_form_to_buffer(area, &form);
    let text = buffer_text(&buf);
    for expected in [
        "New Connection",
        "Name",
        "Host",
        "Port",
        "Username",
        "Auth",
        "Key",
        "Password",
        "Key Path",
        "Passphrase",
        "Save",
        "Cancel",
    ] {
        assert!(
            text.contains(expected),
            "missing {expected} in form:\n{text}"
        );
    }
    assert!(!text.contains("[ Delete ]"));
    assert!(hits.delete.is_none());
    assert!(hits.fields.iter().any(|(f, _)| *f == FormFocus::Name));
    assert!(hits.fields.iter().any(|(f, _)| *f == FormFocus::Passphrase));
    assert_eq!(hits.save.width, "[ Save ]".len() as u16);
    assert!(hits.fields.iter().any(|(f, _)| *f == FormFocus::Auth));

    // Switching auth to password swaps the conditional fields.
    form.set_auth_type(AuthType::Password);
    let (buf, _) = render_form_to_buffer(area, &form);
    let text = buffer_text(&buf);
    assert!(text.contains("Auth"));
    assert!(text.contains("Password"));
    assert!(!text.contains("Key Path"));
    assert!(!text.contains("Passphrase"));

    let existing = connection("c1", "Prod");
    let mut edit = FormModal::new(Some(existing));
    edit.set_auth_type(AuthType::Password);
    let (buf, hits) = render_form_to_buffer(area, &edit);
    let text = buffer_text(&buf);
    assert!(text.contains("Edit Connection"));
    assert!(text.contains("Delete"));
    assert!(hits.delete.is_some());
    assert!(hits.eye.is_some());
}

#[test]
fn connection_form_shows_bullets_for_password_and_reveals_on_eye() {
    let area = Rect::new(0, 0, 100, 32);
    let mut form = FormModal::new(None);
    form.set_auth_type(AuthType::Password);
    form.focus_field_keyboard(FormFocus::Password);
    for ch in "secret".chars() {
        let raw = RawKey::new(ch.to_string(), ch.to_string());
        form.handle_unmatched_key(&normalize_key(&raw));
    }
    let (buf, hits) = render_form_to_buffer(area, &form);
    let text = buffer_text(&buf);
    assert!(text.contains("••••••"), "{text}");
    assert!(!text.contains("secret"), "{text}");
    assert!(hits.eye.is_some());

    form.set_reveal_password(true);
    let (buf, _) = render_form_to_buffer(area, &form);
    let text = buffer_text(&buf);
    assert!(text.contains("secret"), "{text}");
    assert!(!text.contains("••••••"));
}

#[test]
fn connection_form_shows_validation_errors_and_selected_text_replacement() {
    let area = Rect::new(0, 0, 100, 32);
    let mut form = FormModal::new(None);
    let errors = form.try_build().unwrap_err();
    assert_eq!(errors[0], "Name is required");
    let (buf, _) = render_form_to_buffer(area, &form);
    assert!(buffer_text(&buf).contains("Name is required"));

    // Typing into Port after keyboard focus replaces "22" entirely.
    form.focus_field_keyboard(FormFocus::Port);
    for ch in "2222".chars() {
        let raw = RawKey::new(ch.to_string(), ch.to_string());
        form.handle_unmatched_key(&normalize_key(&raw));
    }
    assert_eq!(form.state.port, "2222");
    // Ctrl+A selects all; typing replaces.
    let mut ctrl_a = RawKey::new("a", "a");
    ctrl_a.ctrl = true;
    form.handle_unmatched_key(&normalize_key(&ctrl_a));
    let raw = RawKey::new("9", "9");
    form.handle_unmatched_key(&normalize_key(&raw));
    assert_eq!(form.state.port, "9");
}

#[test]
fn sftp_view_renders_paths_panels_and_command_prompt() {
    use rust_ssh::sftp::tab::SftpState;
    use rust_ssh::sftp::types::{FileItem, PanelSide};
    let dummy = common::DummySftp::new();
    let _client = dummy.client();
    let mut state = SftpState::new("C:\\Users\\me", "/home/me");
    state.local.items = vec![FileItem::directory("docs"), FileItem::file("a.txt", 1024)];
    state.remote.items = vec![FileItem::file("remote.txt", 12)];
    state.remote.viewport_height = 5;
    state.cmd_mode = true;
    state.cmd_buffer = "upload a.txt".to_string();
    state.cmd_cursor = state.cmd_buffer.chars().count();
    state.active_side = PanelSide::Remote;

    let area = Rect::new(0, 0, 100, 20);
    let mut buf = Buffer::empty(area);
    let info = draw_sftp_view(area, &mut buf, &mut state, true);
    let text = buffer_text(&buf);
    assert!(text.contains("Local: C:\\Users\\me"), "{text}");
    assert!(text.contains("Remote: /home/me"), "{text}");
    assert!(text.contains("/docs"));
    assert!(text.contains("a.txt"));
    assert!(text.contains("remote.txt"));
    assert!(text.contains("> upload a.txt"), "{text}");
    assert!(info.cmd_cursor.is_some());
    assert!(info.local_inner.width > 0);
    assert!(info.remote_inner.width > 0);

    // Non-command mode shows the help line; transfer switches it to the cancel hint.
    state.cmd_mode = false;
    state.begin_transfer(rust_ssh::sftp::tab::TransferDirection::Upload, "big.bin");
    let mut buf = Buffer::empty(area);
    let info = draw_sftp_view(area, &mut buf, &mut state, true);
    let text = buffer_text(&buf);
    assert!(text.contains("cancels"), "{text}");
    assert!(info.cmd_cursor.is_none());
}

#[test]
fn sftp_view_keeps_selected_item_visible_in_large_directory() {
    use rust_ssh::sftp::tab::SftpState;
    use rust_ssh::sftp::types::FileItem;
    let mut state = SftpState::new("C:\\local", "/remote");
    state.remote.items = (0..100)
        .map(|i| FileItem::file(format!("remote-file-{i:03}.txt"), i))
        .collect();
    state.remote.selected_index = 99;
    state.remote.ensure_visible();
    let area = Rect::new(0, 0, 100, 20);
    let mut buf = Buffer::empty(area);
    let info = draw_sftp_view(area, &mut buf, &mut state, true);
    let text = buffer_text(&buf);
    assert!(text.contains("remote-file-099"), "{text}");
    assert!(!text.contains("remote-file-000"));
    assert!(state.remote.scroll_offset > 0);
    assert!(info.remote_inner.height > 0);
    // Selected row uses the selection background.
    let inner = info.remote_inner;
    let selected_row_y = inner.y + (99 - state.remote.scroll_offset) as u16;
    assert!(selected_row_y < inner.bottom());
    assert_eq!(
        buf.cell((inner.x + 1, selected_row_y)).unwrap().bg,
        theme::SELECTION
    );
}

#[test]
fn app_render_sets_terminal_cursor_only_when_terminal_focused() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = Buffer::empty(area);
    let cursor = app.render(area, &mut buf);
    assert!(cursor.is_none());
    // Sidebar focus produces no cursor.
    assert_eq!(app.focus(), rust_ssh::keymap::FocusZone::Sidebar);
}

#[test]
fn unused_import_guard() {
    let _ = Color::Reset;
}
