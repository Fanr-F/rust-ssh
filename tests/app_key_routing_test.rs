mod common;

use std::sync::Arc;

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio_util::sync::CancellationToken;

use common::{DummySftp, FakeClipboard};
use rust_ssh::app::clipboard::ReadOutcome;
use rust_ssh::app::{raw_key, App, AppEffect, AppEvent, SftpTab, Tab, TerminalTab};
use rust_ssh::keymap::FocusZone;
use rust_ssh::sftp::tab::{SftpState, TransferDirection};
use rust_ssh::ssh::connection::{SshCommand, SshHandle};
use rust_ssh::ssh::types::SshConnectionState;
use rust_ssh::types::{AuthType, ConnectionConfig};

fn conn(id: &str, name: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig::new(id, name, "example.com", 22, "root", AuthType::Password);
    c.password = Some("secret".to_string());
    c
}

fn key(
    name: &str,
    sequence: &str,
    ctrl: bool,
    shift: bool,
    meta: bool,
) -> rust_ssh::keymap::RawKey {
    raw_key(name, sequence, ctrl, shift, meta)
}

fn plain(name: &str) -> rust_ssh::keymap::RawKey {
    let seq = if name == "space" { " " } else { name };
    raw_key(name, seq, false, false, false)
}

fn press(app: &mut App, raw: &rust_ssh::keymap::RawKey) {
    app.handle_key(raw.clone());
}

fn send_mouse(app: &mut App, event: MouseEvent) {
    app.handle_app_event(AppEvent::Terminal(crossterm::event::Event::Mouse(event)));
}

fn add_connected_terminal(app: &mut App, id: &str, host: &str) -> UnboundedReceiver<SshCommand> {
    let config = ConnectionConfig::new(id, id, host, 22, "root", AuthType::Key);
    let mut tab = TerminalTab::new(id, config, 24, 80);
    let (tx, rx) = mpsc::unbounded_channel();
    tab.ssh = Some(SshHandle::from_parts(tx, CancellationToken::new()));
    tab.state = SshConnectionState::Connected;
    app.tabs_mut().add(Tab::Terminal(tab));
    rx
}

fn terminal_app_one() -> (App, UnboundedReceiver<SshCommand>, Arc<FakeClipboard>) {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard.clone());
    let rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    press(&mut app, &key("right", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Terminal);
    (app, rx, clipboard)
}

fn add_sftp_tab(app: &mut App, id: &str, remote_cwd: &str, remote_home: Option<&str>) {
    let dummy = DummySftp::new();
    let mut state = SftpState::new(app.home_dir().to_string_lossy().to_string(), remote_cwd);
    if let Some(home) = remote_home {
        state = state.with_remote_home(home);
    }
    let config = ConnectionConfig::new(id, id, "sftp.example.com", 22, "root", AuthType::Key);
    let tab = SftpTab::new(id, config, dummy.client(), state);
    app.tabs_mut().add(Tab::Sftp(tab));
    app.tabs_mut().set_active(id);
    press(app, &key("right", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Sftp);
}

fn sftp_mut<'a>(app: &'a mut App, id: &str) -> &'a mut SftpTab {
    app.tabs_mut().get_mut(id).unwrap().as_sftp_mut().unwrap()
}

#[test]
fn ctrl_c_and_ctrl_v_go_to_remote_and_only_ctrl_q_quits() {
    let (mut app, mut rx, clipboard) = terminal_app_one();
    clipboard.set_text("clip");

    press(&mut app, &key("c", "c", true, false, false));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(vec![0x03]));
    assert!(!app.should_quit());

    press(&mut app, &key("v", "v", true, false, false));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(vec![0x16]));
    assert!(clipboard.writes.lock().unwrap().is_empty());

    press(&mut app, &plain("x"));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(b"x".to_vec()));

    press(&mut app, &key("c", "c", true, true, false));
    match rx.try_recv().unwrap() {
        SshCommand::Input(bytes) => assert_eq!(bytes, vec![0x03]),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!app.should_quit());

    let _ = app.take_effects();
    press(&mut app, &key("q", "q", true, false, false));
    assert!(app.should_quit());
    let effects = app.take_effects();
    assert!(effects.iter().any(|e| matches!(e, AppEffect::Quit)));
    assert!(effects
        .iter()
        .any(|e| matches!(e, AppEffect::Disconnect(_))));
}

#[test]
fn unmatched_terminal_keys_are_encoded_and_never_swallowed() {
    let (mut app, mut rx, _clipboard) = terminal_app_one();

    press(&mut app, &key("backspace", "\x7f", false, false, false));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(vec![0x7f]));

    press(&mut app, &key("tab", "\t", false, true, false));
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1b[Z".to_vec())
    );

    press(&mut app, &key("x", "x", false, false, true));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(b"\x1bx".to_vec()));

    // Ctrl+F5 is not the bare global F5 binding, so it is sent to the shell.
    press(&mut app, &key("f5", "", true, false, false));
    match rx.try_recv().unwrap() {
        SshCommand::Input(bytes) => assert_eq!(bytes, b"\x1b[15;5~"),
        other => panic!("unexpected {other:?}"),
    }

    // Shift+Down is not Alt+Down; it is encoded as a modified arrow key.
    press(&mut app, &key("down", "", false, true, false));
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1b[1;2B".to_vec())
    );

    // Application cursor mode switches plain arrows to SS3.
    app.tabs_mut()
        .get_mut("t1")
        .unwrap()
        .as_terminal_mut()
        .unwrap()
        .term
        .feed(b"\x1b[?1h");
    press(&mut app, &key("up", "", false, false, false));
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1bOA".to_vec())
    );
}

#[test]
fn f_keys_switch_tabs_only_when_bare_and_alt_arrows_cycle_and_focus() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let mut rxs = std::collections::HashMap::new();
    for (id, host) in [
        ("a", "a.example.com"),
        ("b", "b.example.com"),
        ("c", "c.example.com"),
    ] {
        rxs.insert(id, add_connected_terminal(&mut app, id, host));
    }
    app.tabs_mut().set_active("a");
    press(&mut app, &key("right", "", false, false, true));

    press(&mut app, &key("f4", "", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("c"));
    press(&mut app, &key("f2", "", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("a"));
    press(&mut app, &key("f12", "", false, false, false));
    // Only 3 tabs exist: jumping to index 10 is a no-op.
    assert_eq!(app.tabs().active_id(), Some("a"));

    // Shift+F4 is not global; it reaches tab "a"'s remote shell.
    press(&mut app, &key("f4", "", false, true, false));
    assert_eq!(app.tabs().active_id(), Some("a"));
    match rxs.get_mut("a").unwrap().try_recv().unwrap() {
        SshCommand::Input(bytes) => assert_eq!(bytes, b"\x1b[1;2S"),
        other => panic!("unexpected {other:?}"),
    }

    // Alt+Down / Alt+Up cycle tabs.
    press(&mut app, &key("down", "", false, false, true));
    assert_eq!(app.tabs().active_id(), Some("b"));
    // Some terminals deliver Alt+Up as an xterm escape sequence without meta.
    press(&mut app, &raw_key("up", "\x1b[1;3A", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("a"));
    press(&mut app, &raw_key("down", "\x1b[1;3B", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("b"));

    press(&mut app, &key("left", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Sidebar);
    press(&mut app, &key("right", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Terminal);

    // Switching tabs focuses the newly active tab content.
    press(&mut app, &key("left", "", false, false, true));
    press(&mut app, &key("f4", "", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("c"));
    assert_eq!(app.focus(), FocusZone::Terminal);
}

#[test]
fn form_modal_captures_keys_and_help_overlays_forms() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![conn("c1", "Prod")], clipboard);
    let rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    press(&mut app, &key("left", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Sidebar);

    press(&mut app, &plain("a"));
    assert!(app.form().is_some());
    assert!(app.take_effects().is_empty());

    // Typing goes into the Name field, not to sidebar shortcuts.
    press(&mut app, &plain("x"));
    press(&mut app, &plain("a"));
    assert_eq!(app.form().unwrap().state.name, "xa");

    // Global tab shortcut is blocked while the form is open.
    press(&mut app, &key("down", "", false, false, true));
    assert!(app.form().is_some());

    // F1 (system scope) opens help on top of the form; any other key closes
    // help without reaching the form field.
    press(&mut app, &key("f1", "", false, false, false));
    assert!(app.help_state().is_some());
    press(&mut app, &plain("z"));
    assert!(app.help_state().is_none());
    assert_eq!(app.form().unwrap().state.name, "xa");

    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(app.form().is_none());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    let _ = rx;
}

#[test]
fn confirm_modal_defaults_to_cancel_blocks_background_and_supports_help_overlay() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![conn("c1", "Prod")], clipboard);

    press(&mut app, &plain("delete"));
    assert!(app.confirm_open());
    // Background shortcuts are swallowed.
    press(&mut app, &plain("a"));
    assert!(app.form().is_none());
    // Enter activates the default-focused Cancel.
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert_eq!(app.connections().len(), 1);

    // Tab moves to Confirm; Enter deletes.
    press(&mut app, &plain("delete"));
    press(&mut app, &plain("tab"));
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert!(app.connections().is_empty());
    assert_eq!(app.status().text, "Deleted: Prod");

    // System F1 opens help over a pending confirmation; closing help returns
    // to the confirmation instead of cancelling it.
    let mut app = App::for_test(vec![conn("c1", "Prod")], FakeClipboard::arc());
    press(&mut app, &plain("delete"));
    press(&mut app, &key("f1", "", false, false, false));
    assert!(app.help_state().is_some());
    assert!(app.confirm_open());
    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(app.help_state().is_none());
    assert!(app.confirm_open());
    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(!app.confirm_open());
    assert_eq!(app.connections().len(), 1);
}

#[test]
fn form_keyboard_flow_validates_and_saves_connection() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    // Submitting an empty form reports the first validation error.
    press(&mut app, &plain("enter"));
    assert!(app.form().is_some());
    assert_eq!(
        app.form().unwrap().error.as_deref(),
        Some("Name is required")
    );
    let frame = {
        let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 100, 32));
        app.render(ratatui::layout::Rect::new(0, 0, 100, 32), &mut buf);
        buf
    };
    let mut all = String::new();
    for y in 0..32 {
        for x in 0..100 {
            all.push_str(frame.cell((x, y)).unwrap().symbol());
        }
    }
    assert!(all.contains("Name is required"));

    for ch in "Prod".chars() {
        press(&mut app, &plain(&ch.to_string()));
    }
    // Tab selects all of Host; type Host.
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &plain("h"));
    // Port: default 22 is selected, typing replaces it with 2222.
    press(&mut app, &key("tab", "\t", false, false, false));
    for ch in "2222".chars() {
        press(&mut app, &plain(&ch.to_string()));
    }
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &plain("u"));
    // Four more Tabs: Auth -> KeyPath -> Passphrase -> Save.
    for _ in 0..4 {
        press(&mut app, &key("tab", "\t", false, false, false));
    }
    press(&mut app, &plain("enter"));
    assert!(app.form().is_none());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert_eq!(app.connections().len(), 1);
    let saved = &app.connections()[0];
    assert_eq!(saved.name, "Prod");
    assert_eq!(saved.host, "h");
    assert_eq!(saved.port, 2222);
    assert_eq!(saved.username, "u");
    assert_eq!(saved.auth_type, AuthType::Key);
    assert_eq!(saved.private_key_path.as_deref(), Some("~/.ssh/id_ed25519"));
    assert_eq!(app.status().text, "Saved: Prod");
}

#[test]
fn form_auth_toggle_and_password_entry_through_app() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    for ch in "Box".chars() {
        press(&mut app, &plain(&ch.to_string()));
    }
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &plain("h"));
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &plain("u"));
    // Move to Auth row and switch to Password with Right.
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &key("right", "", false, false, false));
    assert_eq!(app.form().unwrap().state.auth_type, AuthType::Password);
    // Tab moves to the Password field; Enter submits with a missing password.
    press(&mut app, &key("tab", "\t", false, false, false));
    press(&mut app, &plain("enter"));
    assert_eq!(
        app.form().unwrap().error.as_deref(),
        Some("Password is required when auth type is Password")
    );
    // Password field has replace-on-type enabled from keyboard navigation.
    for ch in "pw".chars() {
        press(&mut app, &plain(&ch.to_string()));
    }
    press(&mut app, &plain("enter"));
    assert!(app.form().is_none());
    let saved = &app.connections()[0];
    assert_eq!(saved.auth_type, AuthType::Password);
    assert_eq!(saved.password.as_deref(), Some("pw"));
    assert_eq!(saved.private_key_path, None);
}

#[test]
fn sftp_esc_cancels_transfer_before_leaving_command_mode() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    add_sftp_tab(&mut app, "s1", "/remote", Some("/home/me"));

    press(&mut app, &plain(":"));
    assert!(sftp_mut(&mut app, "s1").state.cmd_mode);
    assert_eq!(app.status().text, "> _");

    for ch in "echo hi".chars() {
        if ch == ' ' {
            press(&mut app, &plain("space"));
        } else {
            press(&mut app, &plain(&ch.to_string()));
        }
    }
    assert_eq!(sftp_mut(&mut app, "s1").state.cmd_buffer, "echo hi");
    assert_eq!(app.status().text, "> echo hi_");

    press(&mut app, &plain("enter"));
    let state = &sftp_mut(&mut app, "s1").state;
    assert!(state.cmd_mode, "Enter keeps command mode active");
    assert_eq!(state.cmd_buffer, "");
    assert_eq!(state.cmd_history, vec!["echo hi".to_string()]);
    assert_eq!(app.status().text, "Unknown command: echo");
    assert!(app.take_effects().is_empty());

    // Start a transfer and enter command mode again.
    let (id, cancel) = sftp_mut(&mut app, "s1")
        .state
        .begin_transfer(TransferDirection::Upload, "big.bin")
        .unwrap();
    press(&mut app, &plain(":"));
    assert!(sftp_mut(&mut app, "s1").state.cmd_mode);

    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(cancel.is_cancelled());
    assert!(sftp_mut(&mut app, "s1").state.is_transferring());
    assert!(
        sftp_mut(&mut app, "s1").state.cmd_mode,
        "Esc must cancel the transfer instead of leaving command mode"
    );
    assert_eq!(app.status().text, "Cancelling transfer...");

    sftp_mut(&mut app, "s1").state.finish_transfer(id);
    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(!sftp_mut(&mut app, "s1").state.cmd_mode);
    assert_eq!(app.status().text, "Ready");
}

#[test]
fn sftp_browse_keys_prefill_and_panel_switch() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    add_sftp_tab(&mut app, "s1", "/remote", Some("/home/me"));

    {
        let state = &mut sftp_mut(&mut app, "s1").state;
        state.local.items = vec![rust_ssh::sftp::types::FileItem::file("a.txt", 1)];
        state.remote.items = vec![rust_ssh::sftp::types::FileItem::file("b.txt", 2)];
    }

    press(&mut app, &key("tab", "\t", false, false, false));
    assert_eq!(
        sftp_mut(&mut app, "s1").state.active_side,
        rust_ssh::sftp::types::PanelSide::Local
    );
    assert_eq!(app.status().text, "Panel: Local");
    press(&mut app, &key("tab", "\t", false, false, false));
    assert_eq!(
        sftp_mut(&mut app, "s1").state.active_side,
        rust_ssh::sftp::types::PanelSide::Remote
    );
    assert_eq!(app.status().text, "Panel: Remote");

    // Ctrl+U prefills upload with the selected local file and enters command
    // mode without executing.
    let expected_local = app.home_dir().join("a.txt").to_string_lossy().to_string();
    press(&mut app, &key("u", "u", true, false, false));
    let state = &mut sftp_mut(&mut app, "s1").state;
    assert!(state.cmd_mode);
    assert_eq!(
        state.cmd_buffer,
        format!("upload {expected_local} /remote/a.txt")
    );
    assert!(app.take_effects().is_empty());

    press(&mut app, &key("escape", "\x1b", false, false, false));
    let expected_local = app.home_dir().join("b.txt").to_string_lossy().to_string();
    press(&mut app, &key("d", "d", true, false, false));
    let state = &mut sftp_mut(&mut app, "s1").state;
    assert!(state.cmd_mode);
    assert_eq!(
        state.cmd_buffer,
        format!("download /remote/b.txt {expected_local}")
    );
    assert!(app.take_effects().is_empty());

    // Printable characters in command mode are routed to the buffer.
    press(&mut app, &plain("x"));
    assert!(sftp_mut(&mut app, "s1").state.cmd_buffer.ends_with('x'));
}

#[test]
fn terminal_page_keys_route_between_local_scrollback_and_alternate_screen() {
    let (mut app, mut rx, _clipboard) = terminal_app_one();
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);

    {
        let tab = app
            .tabs_mut()
            .get_mut("t1")
            .unwrap()
            .as_terminal_mut()
            .unwrap();
        for i in 0..80 {
            tab.term.feed(format!("line {i}\r\n").as_bytes());
        }
    }
    assert!(
        app.tabs()
            .get("t1")
            .unwrap()
            .as_terminal()
            .unwrap()
            .term
            .scrollback_len()
            > 0
    );

    // Normal screen: PageUp scrolls local scrollback, nothing is sent.
    press(&mut app, &key("pageup", "\x1b[5~", false, false, false));
    let offset = app
        .tabs()
        .get("t1")
        .unwrap()
        .as_terminal()
        .unwrap()
        .term
        .scrollback_offset();
    assert!(offset > 0);
    assert!(rx.try_recv().is_err());

    press(&mut app, &key("pagedown", "\x1b[6~", false, false, false));
    let offset_after = app
        .tabs()
        .get("t1")
        .unwrap()
        .as_terminal()
        .unwrap()
        .term
        .scrollback_offset();
    assert!(offset_after < offset);

    // Enter alternate screen (vim/less/htop): PageUp/PageDown forward to the
    // remote program and snap the local viewport to the bottom.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: rust_ssh::ssh::connection::SshEvent::Data(b"\x1b[?1049h".to_vec()),
    });
    press(&mut app, &key("pageup", "\x1b[5~", false, false, false));
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1b[5~".to_vec())
    );
    assert_eq!(
        app.tabs()
            .get("t1")
            .unwrap()
            .as_terminal()
            .unwrap()
            .term
            .scrollback_offset(),
        0
    );
    press(&mut app, &key("pagedown", "\x1b[6~", false, false, false));
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1b[6~".to_vec())
    );

    // Shift+PageUp always scrolls locally, even in the alternate screen.
    press(&mut app, &key("pageup", "\x1b[5~", false, true, false));
    assert!(rx.try_recv().is_err());
    assert!(
        app.tabs()
            .get("t1")
            .unwrap()
            .as_terminal()
            .unwrap()
            .term
            .scrollback_offset()
            > 0
    );
    press(&mut app, &key("pagedown", "\x1b[6~", false, true, false));
    assert!(rx.try_recv().is_err());

    // Mode 1048 must not be treated as alternate screen.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: rust_ssh::ssh::connection::SshEvent::Data(b"\x1b[?1049l\x1b[?1048h".to_vec()),
    });
    press(&mut app, &key("pagedown", "\x1b[6~", false, false, false));
    assert!(rx.try_recv().is_err());
}

#[test]
fn help_scroll_keys_and_paste_routing() {
    let (mut app, mut rx, clipboard) = terminal_app_one();
    press(&mut app, &key("f1", "", false, false, false));
    assert!(app.help_state().is_some());
    press(&mut app, &key("pagedown", "", false, false, false));
    // Get max scroll by rendering once.
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);
    let max_scroll = app.help_state().unwrap().max_scroll;
    assert!(max_scroll > 0);
    press(&mut app, &key("pagedown", "", false, false, false));
    assert!(app.help_state().unwrap().scroll > 0);
    press(&mut app, &key("pageup", "", false, false, false));
    // Any key closes help; it must not reach the remote terminal.
    press(&mut app, &plain("q"));
    assert!(app.help_state().is_none());
    assert!(rx.try_recv().is_err());

    // Bracketed paste wraps text when the remote enabled mode 2004.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: rust_ssh::ssh::connection::SshEvent::Data(b"\x1b[?2004h".to_vec()),
    });
    app.handle_paste("a\r\nb\r\n");
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"\x1b[200~a\nb\x1b[201~".to_vec())
    );
    assert_eq!(app.status().text, "Pasted to terminal");

    // Without bracketed paste mode, raw normalized text is sent.
    app.tabs_mut()
        .get_mut("t1")
        .unwrap()
        .as_terminal_mut()
        .unwrap()
        .term
        .feed(b"\x1b[?2004l");
    app.handle_paste("plain\r\n");
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(b"plain".to_vec()));

    // Right-click in the terminal pastes system clipboard.
    clipboard.set_text("from-clipboard\r\n");
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 30,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Input(b"from-clipboard".to_vec())
    );
    assert_eq!(app.status().text, "Pasted to terminal");

    // Clipboard read failure maps to status messages without sending bytes.
    clipboard.set_read_outcome(Some(ReadOutcome::Unsupported));
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 30,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(app.status().text, "Clipboard unsupported");
    assert!(rx.try_recv().is_err());
}

#[test]
fn mouse_drag_selection_copies_only_active_tab_text() {
    let (mut app, _rx, clipboard) = terminal_app_one();
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);
    {
        let tab = app
            .tabs_mut()
            .get_mut("t1")
            .unwrap()
            .as_terminal_mut()
            .unwrap();
        tab.term.feed(b"hello\r\n");
    }
    // Terminal inner area starts at (30, 3): sidebar 28 + divider 1 + border 1,
    // toolbar 1 + tab bar 1 + border 1.
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 30,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 34,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 34,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(clipboard.text(), "hello");
    assert_eq!(app.status().text, "Copied to clipboard");
    assert_eq!(app.focus(), FocusZone::Terminal);
}

#[test]
fn terminal_event_entry_routes_paste_and_resize() {
    let (mut app, mut rx, _clipboard) = terminal_app_one();

    app.handle_app_event(AppEvent::Terminal(crossterm::event::Event::Paste(
        "ls\r\n".to_string(),
    )));
    assert_eq!(rx.try_recv().unwrap(), SshCommand::Input(b"ls".to_vec()));

    app.handle_app_event(AppEvent::Terminal(crossterm::event::Event::Resize(82, 26)));
    let (expected_cols, expected_rows) = App::terminal_grid_size((82, 26), app.sidebar_width());
    let tab = app.tabs().get("t1").unwrap().as_terminal().unwrap();
    assert_eq!(tab.term.cols(), expected_cols);
    assert_eq!(tab.term.rows(), expected_rows);
    assert_eq!(
        rx.try_recv().unwrap(),
        SshCommand::Resize {
            cols: u32::from(expected_cols),
            rows: u32::from(expected_rows),
        }
    );
}

#[test]
fn mouse_toolbar_and_divider_work() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);

    // Click the "new" toolbar button.
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(app.form().is_some());
    // Click the Cancel button in the form: find via rendering and button rects
    // are internal; pressing Escape covers closing, so use key here.
    app.handle_key(raw_key("escape", "\x1b", false, false, false));
    assert!(app.form().is_none());

    // Drag the divider to widen the sidebar.
    let before = app.sidebar_width();
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: before,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: before + 6,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: before + 6,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(app.sidebar_width() > before);
    assert!(app.sidebar_width() <= 48);
    // Drag width is relative to the press position (no +1 column offset).
    assert_eq!(app.sidebar_width(), before + 6);

    // Divider width is clamped on tiny terminals.
    app.on_resize(20, 10);
    assert!(app.sidebar_width() <= 18);
}

#[test]
fn confirm_modal_button_wrap_shift_tab_and_resolve_once() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![conn("c1", "Prod")], clipboard);

    // Tab twice wraps from Cancel -> Confirm -> Cancel; Enter then cancels.
    press(&mut app, &plain("delete"));
    press(&mut app, &plain("tab"));
    press(&mut app, &plain("tab"));
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert_eq!(app.connections().len(), 1);

    // Shift+Tab from the default Cancel focus moves to Confirm.
    press(&mut app, &plain("delete"));
    press(&mut app, &key("tab", "\t", false, true, false));
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert!(app.connections().is_empty());

    // Escape resolves the modal exactly once; a following Enter is no longer
    // captured by the confirm scope (and must not re-open/resolve it).
    let mut app = App::for_test(vec![conn("c1", "Prod")], FakeClipboard::arc());
    press(&mut app, &plain("delete"));
    press(&mut app, &key("escape", "\x1b", false, false, false));
    assert!(!app.confirm_open());
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert_eq!(app.connections().len(), 1);
}

#[test]
fn form_enter_on_cancel_cancels_and_enter_on_delete_reopens_after_cancel() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    {
        let form = app.form_mut().unwrap();
        form.name_input = rust_ssh::ui::connection_form::TextInput::new("Prod");
        form.host_input = rust_ssh::ui::connection_form::TextInput::new("h");
        form.username_input = rust_ssh::ui::connection_form::TextInput::new("u");
        form.focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Cancel);
    }
    // The form is valid, but Enter on Cancel must cancel instead of saving.
    press(&mut app, &plain("enter"));
    assert!(app.form().is_none());
    assert!(app.connections().is_empty());
    assert_eq!(app.focus(), FocusZone::Sidebar);

    // Editing an existing connection: Cancel in the confirmation resets the
    // deleting guard, and Enter on Delete can request confirmation again.
    let mut app = App::for_test(vec![conn("c1", "Prod")], FakeClipboard::arc());
    press(&mut app, &plain("e"));
    assert!(app.form().is_some());
    app.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Delete);
    press(&mut app, &plain("enter"));
    assert!(app.confirm_open());
    assert!(app.form().unwrap().deleting);
    // Confirm's default focus is Cancel, so Enter resolves false and returns
    // to the form without deleting.
    press(&mut app, &plain("enter"));
    assert!(!app.confirm_open());
    assert!(app.form().is_some());
    assert!(!app.form().unwrap().deleting);
    assert_eq!(app.connections().len(), 1);
    // Enter on Delete again opens a fresh confirmation, which can confirm.
    press(&mut app, &plain("enter"));
    assert!(app.confirm_open());
    press(&mut app, &plain("tab"));
    press(&mut app, &plain("enter"));
    assert!(app.form().is_none());
    assert!(app.connections().is_empty());
}

#[test]
fn paste_into_unconnected_terminal_warns_without_sending() {
    let clipboard = Arc::new(FakeClipboard::with_text("abc"));
    let mut app = App::for_test(vec![], clipboard);
    let config = ConnectionConfig::new("t1", "t1", "one.example.com", 22, "root", AuthType::Key);
    let mut tab = TerminalTab::new("t1", config, 24, 80);
    tab.state = SshConnectionState::Connecting;
    app.tabs_mut().add(Tab::Terminal(tab));
    app.tabs_mut().set_active("t1");
    press(&mut app, &key("right", "", false, false, true));
    assert_eq!(app.focus(), FocusZone::Terminal);
    app.handle_paste("abc");
    assert_eq!(app.status().text, "Not connected");
    assert_eq!(app.status().kind, rust_ssh::types::StatusKind::Warning);
    assert!(app.take_effects().is_empty());
}

#[test]
fn mouse_sidebar_click_selects_and_double_click_connects() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![conn("c1", "First"), conn("c2", "Second")], clipboard);
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 30);
    app.render(area, &mut buf);

    // Sidebar inner list starts at (1, 2) with two rows per connection.
    let click = |row: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 4,
        row,
        modifiers: KeyModifiers::NONE,
    };
    // Single click on the second connection selects it.
    send_mouse(&mut app, click(4));
    assert_eq!(app.selected_connection_index(), 1);
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert!(app.take_effects().is_empty());

    // Double-click on the second row connects to the selected connection.
    app.render(area, &mut buf);
    // Use two quick clicks on the first item to avoid the single click above
    // being treated as the first half of a double click.
    send_mouse(&mut app, click(2));
    assert_eq!(app.selected_connection_index(), 0);
    send_mouse(&mut app, click(2));
    assert_eq!(app.tabs().len(), 1);
    let effects = app.take_effects();
    assert!(matches!(
        &effects[0],
        AppEffect::Connect { config, .. } if config.id == "c1"
    ));
}

#[test]
fn mouse_tab_single_click_switches_and_double_click_closes() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let _rx1 = add_connected_terminal(&mut app, "t1", "a.example.com");
    let _rx2 = add_connected_terminal(&mut app, "t2", "b.example.com");
    app.tabs_mut().set_active("t1");
    press(&mut app, &key("right", "", false, false, true));
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 30);
    app.render(area, &mut buf);

    // Tab bar starts after sidebar (28) + divider (1): x=29; first tab label
    // starts at x=30; y = toolbar(1). First label width = 5 + title length.
    let first_width = 5 + "SSH: root@a.example.com".len() as u16;
    let second_x = 30 + first_width + 1;
    let click_tab2 = || MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: second_x,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, click_tab2());
    assert_eq!(app.tabs().active_id(), Some("t2"));
    assert_eq!(app.focus(), FocusZone::Terminal);
    assert!(app.take_effects().is_empty());

    // A new app: double-clicking the second tab closes it and falls back to t1.
    let mut app = App::for_test(vec![], FakeClipboard::arc());
    let _rx1 = add_connected_terminal(&mut app, "t1", "a.example.com");
    let _rx2 = add_connected_terminal(&mut app, "t2", "b.example.com");
    app.tabs_mut().set_active("t1");
    app.render(area, &mut buf);
    send_mouse(&mut app, click_tab2());
    send_mouse(&mut app, click_tab2());
    assert_eq!(app.tabs().ids(), vec!["t1"]);
    assert_eq!(app.tabs().active_id(), Some("t1"));
    let effects = app.take_effects();
    assert!(effects
        .iter()
        .any(|e| matches!(e, AppEffect::Disconnect(_))));
}

#[test]
fn mouse_terminal_wheel_scrolls_local_history() {
    let (mut app, _rx, _clipboard) = terminal_app_one();
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);
    {
        let tab = app
            .tabs_mut()
            .get_mut("t1")
            .unwrap()
            .as_terminal_mut()
            .unwrap();
        for i in 0..80 {
            tab.term.feed(format!("wheel line {i}\r\n").as_bytes());
        }
    }
    let wheel = |kind| MouseEvent {
        kind,
        column: 30,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
    let offset = app
        .tabs()
        .get("t1")
        .unwrap()
        .as_terminal()
        .unwrap()
        .term
        .scrollback_offset();
    assert!(offset > 0);
    send_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
    assert!(
        app.tabs()
            .get("t1")
            .unwrap()
            .as_terminal()
            .unwrap()
            .term
            .scrollback_offset()
            < offset
    );
}

#[test]
fn mouse_sftp_panel_double_click_enters_directory_and_right_click_pastes_command() {
    let clipboard = Arc::new(FakeClipboard::with_text("refresh"));
    let mut app = App::for_test(vec![], clipboard.clone());
    let local = tempfile::tempdir().unwrap();
    app.set_home_dir(local.path());
    add_sftp_tab(&mut app, "s1", "/remote", Some("/home/me"));
    let _ = app.take_effects();
    {
        let state = &mut sftp_mut(&mut app, "s1").state;
        state.local.items = vec![
            rust_ssh::sftp::types::FileItem::directory("docs"),
            rust_ssh::sftp::types::FileItem::file("a.txt", 1),
        ];
        state.remote.items = vec![rust_ssh::sftp::types::FileItem::file("r.txt", 2)];
        state.active_side = rust_ssh::sftp::types::PanelSide::Remote;
    }
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 30);
    app.render(area, &mut buf);

    // SFTP content starts at y=2; panels start at y=4; left panel inner list
    // starts at x=30, y=5.
    let click_local = || MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 31,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, click_local());
    assert_eq!(
        sftp_mut(&mut app, "s1").state.active_side,
        rust_ssh::sftp::types::PanelSide::Local
    );
    send_mouse(&mut app, click_local());
    let effects = app.take_effects();
    let expected = local.path().join("docs").to_string_lossy().to_string();
    assert!(matches!(
        &effects[0],
        AppEffect::LoadLocal { request, .. } if request.path == expected
    ));
    assert!(app.status().text.starts_with("Entering "));

    // Right-click outside command mode does nothing.
    let reads_before = clipboard.reads.load(std::sync::atomic::Ordering::SeqCst);
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 40,
            row: 28,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(
        clipboard.reads.load(std::sync::atomic::Ordering::SeqCst),
        reads_before
    );
    assert!(sftp_mut(&mut app, "s1").state.cmd_buffer.is_empty());

    // Enter command mode, then right-click anywhere in the SFTP tab
    // (panels, header, or command line) pastes into the command buffer.
    press(&mut app, &plain(":"));
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 70,
            row: 5,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(sftp_mut(&mut app, "s1").state.cmd_buffer, "refresh");
    assert_eq!(app.status().text, "Pasted to SFTP");

    for (column, row) in [(40, 28), (35, 2)] {
        {
            let state = &mut sftp_mut(&mut app, "s1").state;
            state.cmd_buffer.clear();
            state.cmd_cursor = 0;
        }
        send_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(
            sftp_mut(&mut app, "s1").state.cmd_buffer,
            "refresh",
            "right-click at ({column}, {row})"
        );
    }
}

#[test]
fn mouse_form_eye_reveals_while_held_and_field_click_places_caret() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    {
        let form = app.form_mut().unwrap();
        form.set_auth_type(AuthType::Password);
        form.name_input = rust_ssh::ui::connection_form::TextInput::new("abcd");
        form.focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Password);
        for ch in "pw".chars() {
            form.handle_unmatched_key(&rust_ssh::keymap::normalize_key(&raw_key(
                &ch.to_string(),
                &ch.to_string(),
                false,
                false,
                false,
            )));
        }
        form.focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Name);
    }
    let screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(screen);
    app.render(screen, &mut buf);
    let popup = rust_ssh::ui::connection_form::form_popup_rect(screen, false);
    // Password row is the 6th interior row (after Name/Host/Port/Username/Auth).
    let password_y = popup.y + 1 + 5;
    let eye_x = popup.right() - 4;
    let eye = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: eye_x,
        row: password_y,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, eye);
    assert!(app.form().unwrap().reveal_password);
    let mut revealed_buf = ratatui::buffer::Buffer::empty(screen);
    app.render(screen, &mut revealed_buf);
    let revealed: String = (0..screen.height)
        .map(|y| {
            (0..screen.width)
                .map(|x| revealed_buf.cell((x, y)).unwrap().symbol())
                .collect::<String>()
                + "\n"
        })
        .collect();
    assert!(revealed.contains("pw"), "{revealed}");
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: eye_x,
            row: password_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert!(!app.form().unwrap().reveal_password);

    // Click the Name field: focus moves there, no select-all anchor is set.
    let field_x = popup.x + 1 + 12 + 1;
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 2,
            row: popup.y + 1,
            modifiers: KeyModifiers::NONE,
        },
    );
    let form = app.form().unwrap();
    assert_eq!(form.focus, rust_ssh::ui::connection_form::FormFocus::Name);
    // The text area starts at rect.x + 1, so clicking the cell containing
    // 'b' places the caret between 'a' and 'b' (offset 1).
    assert_eq!(form.name_input.cursor, 1);
    assert_eq!(form.name_input.anchor, None);
}

#[test]
fn mouse_form_drag_selection_maps_cjk_and_scrolled_columns() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    {
        let form = app.form_mut().unwrap();
        form.name_input = rust_ssh::ui::connection_form::TextInput::new("abcdef");
    }
    let screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(screen);
    app.render(screen, &mut buf);
    let popup = rust_ssh::ui::connection_form::form_popup_rect(screen, true);
    let field_x = popup.x + 14;
    let name_y = popup.y + 1;

    // Drag from cell for index 1 to cell for index 4 selects "bcd".
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 2,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: field_x + 5,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: field_x + 5,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    {
        let form = app.form().unwrap();
        assert_eq!(form.name_input.cursor, 4);
        assert_eq!(form.name_input.selection(), Some((1, 4)));
    }
    press(&mut app, &plain("x"));
    assert_eq!(app.form().unwrap().name_input.text(), "axef");

    // CJK wide characters: second cell of a wide char maps after it.
    {
        let form = app.form_mut().unwrap();
        form.name_input = rust_ssh::ui::connection_form::TextInput::new("a中文b");
    }
    app.render(screen, &mut buf);
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 2,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: field_x + 5,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: field_x + 5,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(app.form().unwrap().name_input.selection(), Some((1, 3)));

    // Horizontally scrolled long text: clicking the first visible cell maps to
    // the scrolled viewport start, not to index 0.
    let long: String = (0..70).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    {
        let form = app.form_mut().unwrap();
        form.name_input = rust_ssh::ui::connection_form::TextInput::new(&long);
        form.focus_field_mouse(
            rust_ssh::ui::connection_form::FormFocus::Name,
            Some(long.len()),
        );
    }
    app.render(screen, &mut buf);
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 1,
            row: name_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    let form = app.form().unwrap();
    assert_eq!(form.name_input.cursor, 16);
    assert_eq!(form.name_input.anchor, None);
}

#[test]
fn mouse_form_auth_row_toggles_and_right_click_only_pastes_in_fields() {
    let clipboard = Arc::new(FakeClipboard::with_text("pasted"));
    let mut app = App::for_test(vec![], clipboard.clone());
    press(&mut app, &plain("a"));
    {
        let form = app.form_mut().unwrap();
        form.name_input = rust_ssh::ui::connection_form::TextInput::new("abc");
    }
    let screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(screen);
    app.render(screen, &mut buf);
    let popup = rust_ssh::ui::connection_form::form_popup_rect(screen, true);
    let field_x = popup.x + 14;
    let auth_y = popup.y + 1 + 4;

    // Clicking blank space inside the Auth row toggles auth type.
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 30,
            row: auth_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(app.form().unwrap().state.auth_type, AuthType::Password);
    assert_eq!(
        app.form().unwrap().focus,
        rust_ssh::ui::connection_form::FormFocus::Auth
    );

    // Right-click on the Auth row or popup border must not read the clipboard.
    app.render(screen, &mut buf);
    let popup = rust_ssh::ui::connection_form::form_popup_rect(screen, false);
    let field_x = popup.x + 14;
    let auth_y = popup.y + 1 + 4;
    for (column, row) in [(field_x + 30, auth_y), (popup.x, popup.y)] {
        send_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
    }
    assert_eq!(clipboard.reads.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Right-click inside the Name field focuses/pastes at the clicked offset.
    app.render(screen, &mut buf);
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: field_x + 2,
            row: popup.y + 1,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(clipboard.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    let form = app.form().unwrap();
    assert_eq!(form.focus, rust_ssh::ui::connection_form::FormFocus::Name);
    assert_eq!(form.name_input.text(), "apastedbc");
    assert_eq!(app.status().text, "Pasted to form");
}

#[test]
fn mouse_form_password_field_drag_selects_and_replaces() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, &plain("a"));
    {
        let form = app.form_mut().unwrap();
        form.set_auth_type(AuthType::Password);
        form.focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Password);
        for ch in "secret".chars() {
            form.handle_unmatched_key(&rust_ssh::keymap::normalize_key(&raw_key(
                &ch.to_string(),
                &ch.to_string(),
                false,
                false,
                false,
            )));
        }
        form.focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Name);
    }
    let screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(screen);
    app.render(screen, &mut buf);
    let popup = rust_ssh::ui::connection_form::form_popup_rect(screen, false);
    let field_x = popup.x + 14;
    let password_y = popup.y + 1 + 5;

    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: field_x + 2,
            row: password_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: field_x + 5,
            row: password_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: field_x + 5,
            row: password_y,
            modifiers: KeyModifiers::NONE,
        },
    );
    {
        let form = app.form().unwrap();
        assert_eq!(
            form.focus,
            rust_ssh::ui::connection_form::FormFocus::Password
        );
        assert_eq!(form.password_edit.selection(), Some((1, 4)));
    }
    app.render(screen, &mut buf);
    assert_eq!(
        buf.cell((field_x + 2, password_y)).unwrap().bg,
        rust_ssh::ui::theme::SELECTION
    );
    press(&mut app, &plain("x"));
    let form = app.form().unwrap();
    assert_eq!(form.password_edit.password, "sxet");
    assert_eq!(form.password_edit.selection(), None);
}

#[test]
fn mouse_wheel_scrolls_sidebar_without_moving_selection() {
    let conns: Vec<ConnectionConfig> = (0..20)
        .map(|i| conn(&format!("c{i}"), &format!("Conn{i}")))
        .collect();
    let mut app = App::for_test(conns, FakeClipboard::arc());
    let area = ratatui::layout::Rect::new(0, 0, 100, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 12);
    app.render(area, &mut buf);
    assert_eq!(app.sidebar_scroll_offset(), 0);
    let wheel = |kind| MouseEvent {
        kind,
        column: 5,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
    assert_eq!(app.sidebar_scroll_offset(), 1);
    assert_eq!(app.selected_connection_index(), 0);
    app.render(area, &mut buf);
    assert_eq!(app.sidebar_scroll_offset(), 1);
    send_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
    assert_eq!(app.sidebar_scroll_offset(), 2);
    send_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
    assert_eq!(app.sidebar_scroll_offset(), 1);

    // Selection changes still scroll the viewport as needed.
    for _ in 0..5 {
        press(&mut app, &plain("down"));
    }
    assert_eq!(app.selected_connection_index(), 5);
    assert_eq!(app.sidebar_scroll_offset(), 2);
}

#[test]
fn mouse_wheel_scrolls_sftp_panels_without_moving_selection() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let local = tempfile::tempdir().unwrap();
    app.set_home_dir(local.path());
    add_sftp_tab(&mut app, "s1", "/remote", Some("/home/me"));
    let _ = app.take_effects();
    {
        let state = &mut sftp_mut(&mut app, "s1").state;
        state.remote.items = (0..50)
            .map(|i| rust_ssh::sftp::types::FileItem::file(format!("file-{i:03}.txt"), i))
            .collect();
        state.remote.selected_index = 0;
        state.remote.scroll_offset = 0;
    }
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 30);
    app.render(area, &mut buf);
    let wheel = |kind| MouseEvent {
        kind,
        column: 75,
        row: 8,
        modifiers: KeyModifiers::NONE,
    };
    send_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
    assert_eq!(sftp_mut(&mut app, "s1").state.remote.scroll_offset, 3);
    assert_eq!(sftp_mut(&mut app, "s1").state.remote.selected_index, 0);
    app.render(area, &mut buf);
    assert_eq!(sftp_mut(&mut app, "s1").state.remote.scroll_offset, 3);
    send_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
    assert_eq!(sftp_mut(&mut app, "s1").state.remote.scroll_offset, 6);
    send_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
    assert_eq!(sftp_mut(&mut app, "s1").state.remote.scroll_offset, 3);
}

#[test]
fn mouse_disconnected_terminal_warns_and_skips_selection() {
    let clipboard = Arc::new(FakeClipboard::with_text("clip"));
    let mut app = App::for_test(vec![], clipboard.clone());
    let config = ConnectionConfig::new("t1", "t1", "example.com", 22, "root", AuthType::Key);
    let mut tab = TerminalTab::new("t1", config, 24, 80);
    tab.state = SshConnectionState::Disconnected;
    app.tabs_mut().add(Tab::Terminal(tab));
    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.on_resize(100, 30);
    app.render(area, &mut buf);

    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        send_mouse(
            &mut app,
            MouseEvent {
                kind,
                column: 30,
                row: 3,
                modifiers: KeyModifiers::NONE,
            },
        );
    }
    assert_eq!(app.focus(), FocusZone::Terminal);
    assert!(app
        .tabs()
        .get("t1")
        .unwrap()
        .as_terminal()
        .unwrap()
        .selection
        .is_none());

    send_mouse(
        &mut app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 30,
            row: 3,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(app.status().text, "Not connected");
    assert_eq!(app.status().kind, rust_ssh::types::StatusKind::Warning);
    assert_eq!(clipboard.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn switching_tabs_clears_hidden_terminal_selection_and_isolates_input() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let mut rx1 = add_connected_terminal(&mut app, "t1", "one.example.com");
    let mut rx2 = add_connected_terminal(&mut app, "t2", "two.example.com");
    app.tabs_mut().set_active("t1");
    app.tabs_mut()
        .get_mut("t1")
        .unwrap()
        .as_terminal_mut()
        .unwrap()
        .selection = Some(((0, 0), (0, 2)));
    press(&mut app, &key("right", "", false, false, true));
    // F3 switches to tab 2; the background tab's selection is cleared.
    press(&mut app, &key("f3", "", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("t2"));
    assert!(app
        .tabs()
        .get("t1")
        .unwrap()
        .as_terminal()
        .unwrap()
        .selection
        .is_none());
    press(&mut app, &plain("x"));
    assert!(
        rx1.try_recv().is_err(),
        "background tab must not receive input"
    );
    assert_eq!(rx2.try_recv().unwrap(), SshCommand::Input(b"x".to_vec()));
}

#[test]
fn status_tick_clears_non_error_messages_but_keeps_errors() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let now = std::time::Instant::now();
    app.set_status(rust_ssh::types::StatusMessage::success("done"));
    assert!(!app.tick(now + std::time::Duration::from_secs(5)));
    assert_eq!(app.status().text, "done");
    assert!(app.tick(now + std::time::Duration::from_secs(7)));
    assert_eq!(app.status().text, "Ready");

    app.set_status(rust_ssh::types::StatusMessage::error("boom"));
    assert!(!app.tick(now + std::time::Duration::from_secs(60)));
    assert_eq!(app.status().text, "boom");
}
