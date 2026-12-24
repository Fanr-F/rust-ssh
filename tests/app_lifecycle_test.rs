mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use common::{DummySftp, FakeClipboard};
use rust_ssh::app::{raw_key, App, AppEffect, AppEvent, SftpReady, SftpTab, Tab, TerminalTab};
use rust_ssh::keymap::FocusZone;
use rust_ssh::sftp::file_list::read_local_dir;
use rust_ssh::sftp::tab::{
    CommandOutcome, CompletionCandidate, CompletionStart, LoadRemoteRequest, ReloadTarget,
    SftpState, TransferDirection,
};
use rust_ssh::sftp::types::{FileItem, PanelSide};
use rust_ssh::ssh::connection::{SshCommand, SshEvent, SshHandle};
use rust_ssh::ssh::types::{SshConnectionState, SshErrorKind};
use rust_ssh::storage::connections::{ConnectionStore, StoreOptions};
use rust_ssh::storage::credentials::{CredentialError, CredentialKind, CredentialStore};
use rust_ssh::storage::schema::parse_connections;
use rust_ssh::types::{AuthType, ConnectionConfig, StatusKind, StatusMessage};
use rust_ssh::ui::confirm_dialog::ConfirmRequest;

#[derive(Default)]
struct TestCreds {
    secrets: Mutex<HashMap<(String, CredentialKind), String>>,
    fail_set: AtomicBool,
    delete_calls: Mutex<Vec<String>>,
}

impl TestCreds {
    fn put(&self, id: &str, kind: CredentialKind, value: &str) {
        self.secrets
            .lock()
            .unwrap()
            .insert((id.to_string(), kind), value.to_string());
    }

    fn get(&self, id: &str, kind: CredentialKind) -> Option<String> {
        self.secrets
            .lock()
            .unwrap()
            .get(&(id.to_string(), kind))
            .cloned()
    }
}

impl CredentialStore for TestCreds {
    fn get(&self, id: &str, kind: CredentialKind) -> Result<Option<String>, CredentialError> {
        Ok(self.get(id, kind))
    }

    fn set(
        &self,
        id: &str,
        kind: CredentialKind,
        value: Option<&str>,
    ) -> Result<(), CredentialError> {
        if self.fail_set.load(Ordering::SeqCst) {
            return Err(CredentialError::new("write", "mock keychain failure"));
        }
        let mut secrets = self.secrets.lock().unwrap();
        match value {
            Some(v) if !v.is_empty() => {
                secrets.insert((id.to_string(), kind), v.to_string());
            }
            _ => {
                secrets.remove(&(id.to_string(), kind));
            }
        }
        Ok(())
    }

    fn delete_all(&self, id: &str) -> Result<(), CredentialError> {
        self.delete_calls.lock().unwrap().push(id.to_string());
        let mut secrets = self.secrets.lock().unwrap();
        secrets.remove(&(id.to_string(), CredentialKind::Password));
        secrets.remove(&(id.to_string(), CredentialKind::Passphrase));
        Ok(())
    }
}

struct StoreHarness {
    _dir: tempfile::TempDir,
    store: Arc<ConnectionStore>,
    creds: Arc<TestCreds>,
    config_path: PathBuf,
    fail_writes: Arc<AtomicBool>,
}

fn setup_store(raw_entries: Option<&str>) -> StoreHarness {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    if let Some(raw) = raw_entries {
        fs::write(&config_path, raw).unwrap();
    }
    let creds = Arc::new(TestCreds::default());
    let fail_writes = Arc::new(AtomicBool::new(false));
    let fw = fail_writes.clone();
    let store = Arc::new(ConnectionStore::new(
        StoreOptions::at(&config_path)
            .with_credentials(creds.clone())
            .with_write_file(move |path: &Path, contents: &str| {
                if fw.load(Ordering::SeqCst) {
                    return Err(std::io::Error::other("disk full"));
                }
                fs::write(path, contents)
            }),
    ));
    StoreHarness {
        _dir: dir,
        store,
        creds,
        config_path,
        fail_writes,
    }
}

fn password_config_json() -> String {
    serde_json::json!([{
        "id": "c1",
        "name": "Prod",
        "host": "prod.example.com",
        "port": 22,
        "username": "root",
        "authType": "password",
        "createdAt": "2026-01-01T00:00:00.000Z"
    }])
    .to_string()
}

fn key_config(id: &str, name: &str, host: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig::new(id, name, host, 22, "root", AuthType::Key);
    c.private_key_path = Some("~/.ssh/id_ed25519".to_string());
    c
}

fn press(app: &mut App, raw: rust_ssh::keymap::RawKey) {
    app.handle_key(raw);
}

fn plain(name: &str) -> rust_ssh::keymap::RawKey {
    let seq = if name == "space" { " " } else { name };
    raw_key(name, seq, false, false, false)
}

fn key(name: &str, ctrl: bool, shift: bool, meta: bool) -> rust_ssh::keymap::RawKey {
    raw_key(name, "", ctrl, shift, meta)
}

fn add_connected_terminal(app: &mut App, id: &str, host: &str) -> UnboundedReceiver<SshCommand> {
    let config = key_config(id, id, host);
    let mut tab = TerminalTab::new(id, config, 24, 80);
    let (tx, rx) = mpsc::unbounded_channel();
    tab.ssh = Some(SshHandle::from_parts(tx, CancellationToken::new()));
    tab.state = SshConnectionState::Connected;
    tab.term.feed(format!("{host} ready\r\n").as_bytes());
    app.tabs_mut().add(Tab::Terminal(tab));
    rx
}

fn add_sftp_tab(app: &mut App, id: &str, remote_cwd: &str, remote_home: &str) -> DummySftp {
    let dummy = DummySftp::new();
    let state = SftpState::new(app.home_dir().to_string_lossy().to_string(), remote_cwd)
        .with_remote_home(remote_home);
    let config = key_config(id, id, "sftp.example.com");
    let tab = SftpTab::new(id, config, dummy.client(), state);
    app.tabs_mut().add(Tab::Sftp(tab));
    app.tabs_mut().set_active(id);
    // Alt+Right focuses the active SFTP tab.
    press(app, key("right", false, false, true));
    dummy
}

#[test]
fn start_connect_with_missing_password_reports_error_and_stays_idle() {
    let harness = setup_store(Some(&password_config_json()));
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    assert_eq!(app.connections().len(), 1);
    press(&mut app, plain("enter"));
    assert!(app.tabs().is_empty());
    assert!(app.take_effects().is_empty());
    assert!(
        app.status()
            .text
            .contains("Connection failed: No password is stored for \"Prod\""),
        "{}",
        app.status().text
    );
    assert!(app
        .idle_error()
        .unwrap()
        .contains("No password is stored for \"Prod\""));
    assert_eq!(app.focus(), FocusZone::Sidebar);
}

#[test]
fn corrupt_config_is_fail_closed_and_reported_in_app() {
    let harness = setup_store(Some("{broken"));
    let app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    assert!(app.connections().is_empty());
    assert!(app.status().kind == StatusKind::Error);
    assert!(app.status().text.contains("Could not load connections"));
    assert!(app.idle_error().is_some());
    assert_eq!(fs::read_to_string(&harness.config_path).unwrap(), "{broken");
}

#[test]
fn start_connect_creates_tab_and_emits_connect_with_resolved_credentials() {
    let harness = setup_store(Some(&password_config_json()));
    harness.creds.put("c1", CredentialKind::Password, "secret");
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    press(&mut app, plain("enter"));

    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    let AppEffect::Connect {
        tab_id,
        config,
        cols,
        rows,
    } = &effects[0]
    else {
        panic!("expected Connect effect");
    };
    assert_eq!(config.password.as_deref(), Some("secret"));
    assert_eq!(config.id, "c1");
    assert!(*cols >= 20 && *rows >= 5);
    assert_eq!(app.tabs().len(), 1);
    let tab = app.tabs().get(tab_id).unwrap().as_terminal().unwrap();
    assert_eq!(tab.title, "SSH: root@prod.example.com");
    assert_eq!(tab.state, SshConnectionState::Connecting);
    assert_eq!(tab.term.cols(), *cols);
    assert_eq!(tab.term.rows(), *rows);
    assert_eq!(app.tabs().active_id(), Some(tab_id.as_str()));
    assert_eq!(app.focus(), FocusZone::Terminal);
    assert_eq!(app.status().text, "Connecting to prod.example.com...");
    // The tab config kept metadata only (the effect carries the secret).
    assert_eq!(tab.config.password, None);
}

#[test]
fn connected_event_persists_last_connected_at_and_updates_terminal_state() {
    let harness = setup_store(Some(&password_config_json()));
    harness.creds.put("c1", CredentialKind::Password, "secret");
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    press(&mut app, plain("enter"));
    let tab_id = match app.take_effects().remove(0) {
        AppEffect::Connect { tab_id, .. } => tab_id,
        other => panic!("unexpected effect {other:?}"),
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = SshHandle::from_parts(tx, CancellationToken::new());
    app.handle_app_event(AppEvent::SshHandleReady {
        tab_id: tab_id.clone(),
        handle,
    });
    app.handle_app_event(AppEvent::Ssh {
        tab_id: tab_id.clone(),
        event: SshEvent::Connected,
    });
    {
        let tab = app.tabs().get(&tab_id).unwrap().as_terminal().unwrap();
        assert_eq!(tab.state, SshConnectionState::Connected);
        assert!(tab.ssh.is_some());
    }
    assert_eq!(app.status().text, "Connected to prod.example.com");
    assert_eq!(app.status().kind, StatusKind::Success);
    assert!(app.connections()[0].last_connected_at.is_some());
    let stored = harness.store.get_by_id("c1").unwrap().unwrap();
    assert!(stored.last_connected_at.is_some());
    let raw = fs::read_to_string(&harness.config_path).unwrap();
    let _ = parse_connections(&raw).unwrap();
    assert!(raw.contains("\"lastConnectedAt\""));

    // Data events feed the VT emulator and alt-screen tracker.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: tab_id.clone(),
        event: SshEvent::Data(b"hello from ssh\r\n".to_vec()),
    });
    let tab = app.tabs().get(&tab_id).unwrap().as_terminal().unwrap();
    assert!(tab.term.contents().contains("hello from ssh"));
    assert!(rx.try_recv().is_err());
    // ShellReady is harmless.
    app.handle_app_event(AppEvent::Ssh {
        tab_id,
        event: SshEvent::ShellReady,
    });
}

#[test]
fn last_connected_at_persist_failure_does_not_break_the_connection() {
    let harness = setup_store(Some(&password_config_json()));
    harness.creds.put("c1", CredentialKind::Password, "secret");
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    press(&mut app, plain("enter"));
    let tab_id = match app.take_effects().remove(0) {
        AppEffect::Connect { tab_id, .. } => tab_id,
        other => panic!("unexpected effect {other:?}"),
    };
    harness.fail_writes.store(true, Ordering::SeqCst);
    let (tx, _rx) = mpsc::unbounded_channel();
    app.handle_app_event(AppEvent::SshHandleReady {
        tab_id: tab_id.clone(),
        handle: SshHandle::from_parts(tx, CancellationToken::new()),
    });
    app.handle_app_event(AppEvent::Ssh {
        tab_id: tab_id.clone(),
        event: SshEvent::Connected,
    });
    let tab = app.tabs().get(&tab_id).unwrap().as_terminal().unwrap();
    assert_eq!(tab.state, SshConnectionState::Connected);
    assert_eq!(app.status().text, "Connected to prod.example.com");
    assert_eq!(app.status().kind, StatusKind::Success);
    // Not persisted due to write failure.
    assert!(harness
        .store
        .get_by_id("c1")
        .unwrap()
        .unwrap()
        .last_connected_at
        .is_none());
}

#[test]
fn error_event_closes_only_the_failing_tab_and_reports_host() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let _rx1 = add_connected_terminal(&mut app, "t1", "slow.example.com");
    let _rx2 = add_connected_terminal(&mut app, "t2", "fast.example.com");
    app.tabs_mut().set_active("t2");
    press(&mut app, key("right", false, false, true));
    assert_eq!(app.focus(), FocusZone::Terminal);

    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: SshEvent::Error {
            kind: SshErrorKind::Timeout,
            message: "Timed out while waiting for handshake".to_string(),
        },
    });
    let ids = app.tabs().ids();
    assert_eq!(ids, vec!["t2"]);
    assert_eq!(app.tabs().active_id(), Some("t2"));
    assert_eq!(app.focus(), FocusZone::Terminal);
    assert!(app.status().text.contains("slow.example.com"));
    assert!(app
        .status()
        .text
        .contains("Timed out while waiting for handshake"));
    assert_eq!(app.status().kind, StatusKind::Error);
    let effects = app.take_effects();
    assert!(effects
        .iter()
        .any(|e| matches!(e, AppEffect::Disconnect(_))));
    // Active tab is untouched.
    assert!(app
        .tabs()
        .get("t2")
        .unwrap()
        .as_terminal()
        .unwrap()
        .term
        .contents()
        .contains("fast.example.com ready"));
    assert!(app.idle_error().is_none());

    // Failing the visible tab closes it and shows the error in the idle panel.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t2".to_string(),
        event: SshEvent::Error {
            kind: SshErrorKind::HostKey,
            message: "Host key changed".to_string(),
        },
    });
    assert!(app.tabs().is_empty());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert_eq!(app.idle_error(), Some("Host key changed"));
    assert!(app.status().text.contains("fast.example.com"));
    assert!(app.status().text.contains("Host key changed"));
}

#[test]
fn shell_closed_closes_tab_and_later_closed_event_is_ignored() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: SshEvent::ShellClosed,
    });
    assert!(app.tabs().is_empty());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert_eq!(app.status().text, "Connection closed (one.example.com)");
    assert_eq!(app.status().kind, StatusKind::Warning);
    assert!(app.idle_error().is_none());
    let _ = app.take_effects();

    app.set_status(StatusMessage::success("kept"));
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: SshEvent::Closed,
    });
    assert_eq!(app.status().text, "kept");
    assert!(app.take_effects().is_empty());
}

#[test]
fn sftp_open_requires_connected_active_tab_and_emits_effect() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    press(&mut app, key("e", true, false, false));
    assert_eq!(app.status().text, "No active connection");
    assert!(app.take_effects().is_empty());

    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    // Simulate a not-yet-connected tab.
    app.tabs_mut()
        .get_mut("t1")
        .unwrap()
        .as_terminal_mut()
        .unwrap()
        .state = SshConnectionState::Connecting;
    app.tabs_mut().set_active("t1");
    press(&mut app, key("e", true, false, false));
    assert_eq!(app.status().text, "Not connected");
    assert!(app.take_effects().is_empty());

    app.tabs_mut()
        .get_mut("t1")
        .unwrap()
        .as_terminal_mut()
        .unwrap()
        .state = SshConnectionState::Connected;
    press(&mut app, key("e", true, false, false));
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    match &effects[0] {
        AppEffect::OpenSftp {
            tab_id,
            origin_tab_id,
            config,
        } => {
            assert!(tab_id.starts_with("sftp-"));
            assert_eq!(origin_tab_id, "t1");
            assert_eq!(config.host, "one.example.com");
        }
        other => panic!("unexpected effect {other:?}"),
    }
    assert_eq!(app.status().text, "Opening SFTP to one.example.com...");
}

#[test]
fn sftp_connect_results_create_or_reject_the_tab() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    app.set_home_dir("C:\\Users\\tester");
    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    let config = key_config("c1", "Prod", "one.example.com");

    // Failure: no tab is added and the origin remains active.
    app.handle_app_event(AppEvent::SftpConnectFinished {
        tab_id: "sftp-fail".to_string(),
        origin_tab_id: "t1".to_string(),
        config: config.clone(),
        local_path: "C:\\Users\\tester".to_string(),
        result: Err("permission denied".to_string()),
    });
    assert_eq!(app.tabs().len(), 1);
    assert_eq!(app.tabs().active_id(), Some("t1"));
    assert_eq!(app.status().text, "SFTP error: permission denied");
    assert_eq!(app.status().kind, StatusKind::Error);
    assert!(app.take_effects().is_empty());

    // Success: creates and focuses the SFTP tab, queues initial loads.
    let dummy = DummySftp::new();
    app.handle_app_event(AppEvent::SftpConnectFinished {
        tab_id: "sftp-1".to_string(),
        origin_tab_id: "t1".to_string(),
        config: config.clone(),
        local_path: "C:\\Users\\tester".to_string(),
        result: Ok(SftpReady {
            client: dummy.client(),
            remote_home: "/home/tester".to_string(),
        }),
    });
    assert_eq!(app.tabs().len(), 2);
    assert_eq!(app.tabs().active_id(), Some("sftp-1"));
    assert_eq!(app.focus(), FocusZone::Sftp);
    assert_eq!(app.status().text, "SFTP connected to one.example.com");
    let tab = app.tabs().get("sftp-1").unwrap().as_sftp().unwrap();
    assert_eq!(tab.title, "⇄ SFTP: root@one.example.com");
    assert_eq!(tab.state.remote.current_path, "/home/tester");
    assert_eq!(tab.state.remote_home.as_deref(), Some("/home/tester"));

    let effects = app.take_effects();
    assert_eq!(effects.len(), 2);
    let mut local_req = None;
    let mut remote_req = None;
    for effect in effects {
        match effect {
            AppEffect::LoadLocal { request, .. } => local_req = Some(request),
            AppEffect::LoadRemote { request, .. } => remote_req = Some(request),
            other => panic!("unexpected effect {other:?}"),
        }
    }
    let local_req = local_req.unwrap();
    assert_eq!(local_req.path, "C:\\Users\\tester");
    assert!(local_req.hide_system);
    let remote_req = remote_req.unwrap();
    assert_eq!(remote_req.path, "/home/tester");

    // Deliver load results: current tokens update state; stale tokens ignored.
    let stale_token = local_req.token + 100;
    app.handle_app_event(AppEvent::SftpLocalLoaded {
        tab_id: "sftp-1".to_string(),
        token: stale_token,
        path: "C:\\stale".to_string(),
        result: Ok(vec![FileItem::file("stale.txt", 1)]),
    });
    assert!(app
        .tabs()
        .get("sftp-1")
        .unwrap()
        .as_sftp()
        .unwrap()
        .state
        .local
        .items
        .is_empty());

    app.handle_app_event(AppEvent::SftpLocalLoaded {
        tab_id: "sftp-1".to_string(),
        token: local_req.token,
        path: local_req.path.clone(),
        result: Ok(vec![
            FileItem::directory("docs"),
            FileItem::file("a.txt", 1),
        ]),
    });
    app.handle_app_event(AppEvent::SftpRemoteLoaded {
        tab_id: "sftp-1".to_string(),
        token: remote_req.token,
        path: "/home/tester".to_string(),
        result: Ok(vec![FileItem::file("remote.txt", 2)]),
    });
    let state = &app.tabs().get("sftp-1").unwrap().as_sftp().unwrap().state;
    assert_eq!(state.local.items.len(), 2);
    assert_eq!(state.remote.items.len(), 1);
    assert_eq!(state.remote.current_path, "/home/tester");

    // A result for a closed origin is cancelled and the client is closed.
    app.close_tab("t1");
    let _ = app.take_effects();
    app.handle_app_event(AppEvent::SftpConnectFinished {
        tab_id: "sftp-cancelled".to_string(),
        origin_tab_id: "t1".to_string(),
        config,
        local_path: "C:\\Users\\tester".to_string(),
        result: Ok(SftpReady {
            client: dummy.client(),
            remote_home: "/home/tester".to_string(),
        }),
    });
    assert_eq!(app.tabs().len(), 1);
    assert_eq!(app.status().text, "SFTP cancelled: connection closed");
    let effects = app.take_effects();
    assert!(effects.iter().any(|e| matches!(e, AppEffect::CloseSftp(_))));
}

#[test]
fn switching_to_sftp_tab_refreshes_with_two_second_ttl() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    app.set_home_dir("C:\\local");
    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    // add_sftp_tab left s1 active with focus Sftp.
    let _ = app.take_effects();

    // Switch to the terminal tab: no SFTP loads.
    press(&mut app, key("f2", false, false, false));
    assert_eq!(app.tabs().active_id(), Some("t1"));
    assert!(app.take_effects().is_empty());

    // Switch back to SFTP: first activation triggers a refresh pair.
    press(&mut app, raw_key("up", "\x1b[1;3A", false, false, false));
    let effects = app.take_effects();
    assert_eq!(effects.len(), 2);

    // Switch away and back within TTL: no reload.
    press(&mut app, key("f2", false, false, false));
    press(&mut app, raw_key("down", "\x1b[1;3B", false, false, false));
    assert!(app.take_effects().is_empty());

    // Force TTL expiry and switch away/back: reload happens again.
    app.tabs_mut()
        .get_mut("s1")
        .unwrap()
        .as_sftp_mut()
        .unwrap()
        .state
        .last_refresh = Some(Instant::now() - Duration::from_secs(3));
    press(&mut app, key("f2", false, false, false));
    press(&mut app, raw_key("down", "\x1b[1;3B", false, false, false));
    assert_eq!(app.take_effects().len(), 2);
}

#[test]
fn sftp_upload_effect_progress_cancel_and_reload_lifecycle() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let local = tempfile::tempdir().unwrap();
    fs::write(local.path().join("a.txt"), "payload").unwrap();
    app.set_home_dir(local.path());
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();

    press(&mut app, plain(":"));
    for ch in "upload a.txt".chars() {
        if ch == ' ' {
            press(&mut app, plain("space"));
        } else {
            press(&mut app, plain(&ch.to_string()));
        }
    }
    press(&mut app, plain("enter"));
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    let AppEffect::ExecuteSftpPlan {
        tab_id,
        plan,
        context,
        ..
    } = &effects[0]
    else {
        panic!("expected ExecuteSftpPlan");
    };
    assert_eq!(tab_id, "s1");
    assert!(matches!(plan, rust_ssh::sftp::tab::SftpPlan::Upload { .. }));
    let transfer_id = context.transfer_id.expect("upload has a transfer id");
    let cancel = context.cancel.clone();
    assert!(!cancel.is_cancelled());
    {
        let state = &app.tabs().get("s1").unwrap().as_sftp().unwrap().state;
        assert!(state.cmd_mode, "command mode persists after execution");
        assert!(state.transfer.is_some());
        assert_eq!(state.helper_line(), rust_ssh::sftp::tab::HELP_LINE_TRANSFER);
    }
    assert!(app.status().text.contains("Uploading"));
    assert!(app.status().text.contains("(Esc to cancel)"));

    // Progress updates update state and status bar text.
    app.handle_app_event(AppEvent::SftpCommandProgress {
        tab_id: "s1".to_string(),
        transfer_id,
        transferred: 512,
        total: 1024,
    });
    assert!(
        app.status()
            .text
            .contains("Uploading a.txt 50% (512B/1.0K)"),
        "{}",
        app.status().text
    );
    assert_eq!(
        app.tabs()
            .get("s1")
            .unwrap()
            .as_sftp()
            .unwrap()
            .state
            .transfer
            .as_ref()
            .unwrap()
            .transferred,
        512
    );

    // Esc cancels the token but keeps the transfer state until completion.
    press(&mut app, key("escape", false, false, false));
    assert!(cancel.is_cancelled());
    assert!(app
        .tabs()
        .get("s1")
        .unwrap()
        .as_sftp()
        .unwrap()
        .state
        .is_transferring());
    assert_eq!(app.status().text, "Cancelling transfer...");

    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "s1".to_string(),
        outcome: CommandOutcome {
            ok: false,
            status: StatusMessage::warning("Upload cancelled: a.txt"),
            reloads: vec![ReloadTarget::current(PanelSide::Remote)],
            transfer_finished: true,
            transfer_id: Some(transfer_id),
        },
    });
    assert!(!app
        .tabs()
        .get("s1")
        .unwrap()
        .as_sftp()
        .unwrap()
        .state
        .is_transferring());
    assert_eq!(app.status().text, "Upload cancelled: a.txt");
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    assert!(
        matches!(&effects[0], AppEffect::LoadRemote { request, .. } if request.path == "/remote")
    );

    // Download starts its own transfer. Command mode persisted, so type the
    // command directly without pressing `:` again.
    for ch in "download /remote/b.txt".chars() {
        if ch == ' ' {
            press(&mut app, plain("space"));
        } else {
            press(&mut app, plain(&ch.to_string()));
        }
    }
    press(&mut app, plain("enter"));
    let effects = app.take_effects();
    let AppEffect::ExecuteSftpPlan { plan, context, .. } = &effects[0] else {
        panic!("expected plan effect");
    };
    assert!(matches!(
        plan,
        rust_ssh::sftp::tab::SftpPlan::Download { .. }
    ));
    assert!(context.transfer_id.is_some());
    assert!(app.status().text.contains("Downloading"));
    let download_id = context.transfer_id.unwrap();
    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "s1".to_string(),
        outcome: CommandOutcome {
            ok: true,
            status: StatusMessage::success("Downloaded: b.txt"),
            reloads: vec![ReloadTarget::current(PanelSide::Local)],
            transfer_finished: true,
            transfer_id: Some(download_id),
        },
    });
    assert_eq!(app.status().text, "Downloaded: b.txt");
    let effects = app.take_effects();
    assert!(matches!(&effects[0], AppEffect::LoadLocal { .. }));
}

#[test]
fn sftp_second_transfer_is_rejected_while_one_is_running() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let local = tempfile::tempdir().unwrap();
    fs::write(local.path().join("a.txt"), "x").unwrap();
    app.set_home_dir(local.path());
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();
    let (id, _) = app
        .tabs_mut()
        .get_mut("s1")
        .unwrap()
        .as_sftp_mut()
        .unwrap()
        .state
        .begin_transfer(TransferDirection::Upload, "existing.bin")
        .unwrap();
    press(&mut app, plain(":"));
    for ch in "upload a.txt".chars() {
        press(
            &mut app,
            if ch == ' ' {
                plain("space")
            } else {
                plain(&ch.to_string())
            },
        );
    }
    press(&mut app, plain("enter"));
    assert!(app.take_effects().is_empty());
    assert_eq!(
        app.status().text,
        "Another transfer is running — press Esc to cancel it"
    );
    assert_eq!(
        app.tabs()
            .get("s1")
            .unwrap()
            .as_sftp()
            .unwrap()
            .state
            .transfer
            .as_ref()
            .unwrap()
            .id,
        id
    );
}

#[test]
fn sftp_refresh_command_sets_initial_status_and_reloads_both_panels() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();
    press(&mut app, plain(":"));
    for ch in "refresh".chars() {
        press(&mut app, plain(&ch.to_string()));
    }
    press(&mut app, plain("enter"));
    assert_eq!(app.status().text, "Refreshing...");
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    let AppEffect::ExecuteSftpPlan { plan, context, .. } = &effects[0] else {
        panic!("expected plan effect");
    };
    assert_eq!(*plan, rust_ssh::sftp::tab::SftpPlan::Refresh);
    assert!(context.transfer_id.is_none());

    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "s1".to_string(),
        outcome: CommandOutcome {
            ok: true,
            status: StatusMessage::success("Refreshed"),
            reloads: vec![
                ReloadTarget::current(PanelSide::Local),
                ReloadTarget::current(PanelSide::Remote),
            ],
            transfer_finished: false,
            transfer_id: None,
        },
    });
    assert_eq!(app.status().text, "Refreshed");
    let effects = app.take_effects();
    assert_eq!(effects.len(), 2);
    assert!(effects
        .iter()
        .any(|e| matches!(e, AppEffect::LoadLocal { .. })));
    assert!(effects
        .iter()
        .any(|e| matches!(e, AppEffect::LoadRemote { .. })));
}

#[test]
fn sftp_completion_effect_and_result_update_command_buffer() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    app.set_home_dir("C:\\local");
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();
    press(&mut app, plain(":"));
    for ch in "download do".chars() {
        press(
            &mut app,
            if ch == ' ' {
                plain("space")
            } else {
                plain(&ch.to_string())
            },
        );
    }
    press(&mut app, raw_key("tab", "\t", false, false, false));
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    let AppEffect::CompletePath {
        tab_id, request, ..
    } = &effects[0]
    else {
        panic!("expected CompletePath");
    };
    assert_eq!(tab_id, "s1");
    assert_eq!(request.side, PanelSide::Remote);
    assert_eq!(request.directory, "/remote");
    assert_eq!(request.prefix, "do");
    let request_id = request.id;

    app.handle_app_event(AppEvent::SftpCompletionFinished {
        tab_id: "s1".to_string(),
        request_id,
        result: Ok(vec![CompletionCandidate {
            name: "docs".to_string(),
            is_directory: true,
        }]),
    });
    let state = &app.tabs().get("s1").unwrap().as_sftp().unwrap().state;
    assert_eq!(state.cmd_buffer, "download docs/");
    assert_eq!(app.status().text, "> download docs/_");

    // Completion request via SftpState start_completion directly also verifies
    // command-name completion stays synchronous in the App path.
    let start = app
        .tabs_mut()
        .get_mut("s1")
        .unwrap()
        .as_sftp_mut()
        .unwrap()
        .state
        .start_completion();
    assert!(matches!(
        start,
        CompletionStart::Handled | CompletionStart::Path(_)
    ));
}

#[tokio::test]
async fn confirm_requested_event_is_answered_through_the_modal() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let request = ConfirmRequest::new("Delete remote item", "Delete file \"a\"?")
        .confirm_label("Delete")
        .danger(true);

    let (tx, rx) = oneshot::channel();
    app.handle_app_event(AppEvent::ConfirmRequested {
        request: request.clone(),
        responder: tx,
    });
    assert!(app.confirm_open());
    // Tab -> Confirm, Enter -> true.
    press(&mut app, plain("tab"));
    press(&mut app, plain("enter"));
    assert!(!app.confirm_open());
    assert!(rx.await.unwrap());

    let (tx, rx) = oneshot::channel();
    app.handle_app_event(AppEvent::ConfirmRequested {
        request,
        responder: tx,
    });
    // Escape cancels.
    press(&mut app, key("escape", false, false, false));
    assert!(!app.confirm_open());
    assert!(!rx.await.unwrap());
}

#[test]
fn closing_sftp_tab_cancels_transfer_and_keeps_terminal_tab() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.set_home_dir("C:\\local");
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();
    let (_, cancel) = app
        .tabs_mut()
        .get_mut("s1")
        .unwrap()
        .as_sftp_mut()
        .unwrap()
        .state
        .begin_transfer(TransferDirection::Download, "big.bin")
        .unwrap();

    app.close_tab("s1");
    assert!(cancel.is_cancelled());
    assert_eq!(app.tabs().len(), 1);
    assert_eq!(app.tabs().active_id(), Some("t1"));
    assert_eq!(app.focus(), FocusZone::Terminal);
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    assert!(matches!(effects[0], AppEffect::CloseSftp(_)));

    // Idempotent close: no further effects.
    app.close_tab("s1");
    assert!(app.take_effects().is_empty());

    // Closing the terminal tab disconnects and returns to idle (not quit).
    app.close_tab("t1");
    assert!(app.tabs().is_empty());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert!(!app.should_quit());
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    assert!(matches!(effects[0], AppEffect::Disconnect(_)));
}

#[tokio::test]
async fn form_add_edit_delete_round_trip_with_store() {
    let harness = setup_store(None);
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    assert!(app.connections().is_empty());

    // Add via keyboard: Box / h / 2222 / u / password pw.
    press(&mut app, plain("a"));
    for ch in "Box".chars() {
        press(&mut app, plain(&ch.to_string()));
    }
    press(&mut app, raw_key("tab", "\t", false, false, false));
    press(&mut app, plain("h"));
    press(&mut app, raw_key("tab", "\t", false, false, false));
    for ch in "2222".chars() {
        press(&mut app, plain(&ch.to_string()));
    }
    press(&mut app, raw_key("tab", "\t", false, false, false));
    press(&mut app, plain("u"));
    press(&mut app, raw_key("tab", "\t", false, false, false));
    press(&mut app, key("right", false, false, false));
    press(&mut app, raw_key("tab", "\t", false, false, false));
    for ch in "pw".chars() {
        press(&mut app, plain(&ch.to_string()));
    }
    press(&mut app, plain("enter"));
    assert!(app.form().is_none(), "form closes after successful save");
    assert_eq!(app.connections().len(), 1);
    let saved = app.connections()[0].clone();
    assert_eq!(saved.name, "Box");
    assert_eq!(saved.port, 2222);
    assert_eq!(saved.auth_type, AuthType::Password);
    assert_eq!(
        saved.password, None,
        "secrets are not kept in metadata list"
    );
    assert_eq!(
        harness
            .creds
            .get(&saved.id, CredentialKind::Password)
            .as_deref(),
        Some("pw")
    );
    let raw = fs::read_to_string(&harness.config_path).unwrap();
    assert!(!raw.contains("\"pw\""));
    assert!(!raw.contains("\"password\":"));
    let parsed = parse_connections(&raw).unwrap();
    assert_eq!(parsed[0].name, "Box");
    assert_eq!(parsed[0].password, None);

    // Edit: credentials hydrate into the form; saving failure keeps form open.
    press(&mut app, plain("e"));
    assert_eq!(app.form().unwrap().state.password, "pw");
    harness.fail_writes.store(true, Ordering::SeqCst);
    app.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Save);
    press(&mut app, plain("enter"));
    assert!(app.form().is_some(), "failed save must keep the form open");
    assert!(app
        .form()
        .unwrap()
        .error
        .as_deref()
        .unwrap_or_default()
        .contains("Save failed"));
    assert!(app.status().text.contains("Save failed"));
    assert_eq!(
        harness
            .creds
            .get(&saved.id, CredentialKind::Password)
            .as_deref(),
        Some("pw")
    );

    // Retry after the disk recovers: rename the connection.
    harness.fail_writes.store(false, Ordering::SeqCst);
    app.form_mut().unwrap().name_input = rust_ssh::ui::connection_form::TextInput::new("Box2");
    app.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Save);
    press(&mut app, plain("enter"));
    assert!(app.form().is_none());
    assert_eq!(app.connections()[0].name, "Box2");
    assert!(app.status().text.contains("Saved"));
    assert_eq!(
        harness
            .creds
            .get(&saved.id, CredentialKind::Password)
            .as_deref(),
        Some("pw")
    );

    // Delete from sidebar with confirmation; also deletes credentials.
    press(&mut app, plain("delete"));
    assert!(app.confirm_open());
    press(&mut app, plain("tab"));
    press(&mut app, plain("enter"));
    assert!(!app.confirm_open());
    assert!(app.connections().is_empty());
    assert!(harness.store.get_all().unwrap().is_empty());
    assert!(harness
        .creds
        .delete_calls
        .lock()
        .unwrap()
        .contains(&saved.id));
    assert_eq!(app.status().text, "Deleted: Box2");
}

#[test]
fn edit_form_delete_cancel_keeps_connection_and_form() {
    let harness = setup_store(None);
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    // Seed a connection directly.
    let config = key_config("c1", "Prod", "example.com");
    harness.store.add(config).unwrap();
    let mut app2 = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    let _ = &mut app;
    press(&mut app2, plain("e"));
    assert!(app2.form().is_some());
    app2.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Delete);
    press(&mut app2, plain("enter"));
    assert!(app2.confirm_open());
    // Escape cancels delete; form remains open and connection remains.
    press(&mut app2, key("escape", false, false, false));
    assert!(!app2.confirm_open());
    assert!(app2.form().is_some());
    assert_eq!(app2.connections().len(), 1);
    // Confirm delete: removes the connection and closes the form.
    app2.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Delete);
    press(&mut app2, plain("enter"));
    press(&mut app2, plain("tab"));
    press(&mut app2, plain("enter"));
    assert!(app2.form().is_none());
    assert!(app2.connections().is_empty());
    assert_eq!(app2.status().text, "Deleted: Prod");
}

#[test]
fn paste_routing_for_form_sftp_and_sidebar() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    // Sidebar has no paste target.
    app.handle_paste("x");
    assert_eq!(app.status().text, "Nothing to paste to");
    assert_eq!(app.status().kind, StatusKind::Warning);

    // Form paste goes into the focused field and reports status.
    press(&mut app, plain("a"));
    app.handle_paste("Hello\r\nWorld");
    assert_eq!(app.form().unwrap().name_input.text(), "HelloWorld");
    assert_eq!(app.status().text, "Pasted to form");
    press(&mut app, key("escape", false, false, false));

    // SFTP: command mode accepts paste; browse mode does not.
    app.set_home_dir("C:\\local");
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();
    app.handle_paste("cd /tmp");
    assert_eq!(app.status().text, "Nothing to paste to");
    press(&mut app, plain(":"));
    app.handle_paste("cd /tmp");
    assert_eq!(
        app.tabs()
            .get("s1")
            .unwrap()
            .as_sftp()
            .unwrap()
            .state
            .cmd_buffer,
        "cd /tmp"
    );
    assert_eq!(app.status().text, "Pasted to SFTP");
}

#[test]
fn edit_keeps_selected_connection_and_delete_falls_back_to_nearest() {
    let harness = setup_store(None);
    for (id, name) in [("c1", "First"), ("c2", "Second"), ("c3", "Third")] {
        harness
            .store
            .add(key_config(id, name, "example.com"))
            .unwrap();
    }
    let mut app = App::new(Some(harness.store.clone()), FakeClipboard::arc());
    assert_eq!(app.connections().len(), 3);
    // Select the second connection.
    press(&mut app, plain("down"));
    assert_eq!(app.selected_connection_index(), 1);

    // Edit and save: selection stays on the edited connection id.
    press(&mut app, plain("e"));
    app.form_mut().unwrap().name_input =
        rust_ssh::ui::connection_form::TextInput::new("Second Renamed");
    app.form_mut()
        .unwrap()
        .focus_field_keyboard(rust_ssh::ui::connection_form::FormFocus::Save);
    press(&mut app, plain("enter"));
    assert!(app.form().is_none());
    assert_eq!(app.selected_connection_index(), 1);
    assert_eq!(app.connections()[1].name, "Second Renamed");

    // Delete the selected second connection: selection falls back to a
    // neighbouring remaining connection (first).
    press(&mut app, plain("delete"));
    press(&mut app, plain("tab"));
    press(&mut app, plain("enter"));
    assert_eq!(app.connections().len(), 2);
    assert_eq!(app.selected_connection_index(), 0);
    assert_eq!(app.connections()[0].id, "c1");
    assert_eq!(app.status().text, "Deleted: Second Renamed");
}

#[test]
fn background_shell_close_does_not_disturb_active_terminal_tab() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let mut rx1 = add_connected_terminal(&mut app, "t1", "background.example.com");
    let _rx2 = add_connected_terminal(&mut app, "t2", "active.example.com");
    app.tabs_mut().set_active("t2");
    press(&mut app, key("right", false, false, true));
    assert_eq!(app.focus(), FocusZone::Terminal);

    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: SshEvent::ShellClosed,
    });
    assert_eq!(app.tabs().ids(), vec!["t2"]);
    assert_eq!(app.tabs().active_id(), Some("t2"));
    assert_eq!(app.focus(), FocusZone::Terminal);
    assert_eq!(
        app.status().text,
        "Connection closed (background.example.com)"
    );
    assert_eq!(app.status().kind, StatusKind::Warning);
    assert!(app
        .tabs()
        .get("t2")
        .unwrap()
        .as_terminal()
        .unwrap()
        .term
        .contents()
        .contains("active.example.com ready"));
    // The closed tab's handle receives a disconnect effect, not the active one.
    let effects = app.take_effects();
    assert_eq!(effects.len(), 1);
    assert!(matches!(effects[0], AppEffect::Disconnect(_)));
    // The background handle may only be closed when the runtime executes the
    // effect; no channel close was triggered by the active tab.
    assert!(rx1.try_recv().is_err());

    // Closing the same background tab again via a late Closed event is a no-op.
    app.handle_app_event(AppEvent::Ssh {
        tab_id: "t1".to_string(),
        event: SshEvent::Closed,
    });
    assert!(app.take_effects().is_empty());
    assert_eq!(app.tabs().active_id(), Some("t2"));
}

#[test]
fn closing_terminal_tab_twice_disconnects_once_and_renders_idle() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    let _rx = add_connected_terminal(&mut app, "t1", "one.example.com");
    app.tabs_mut().set_active("t1");
    app.close_tab("t1");
    app.close_tab("t1");
    let effects = app.take_effects();
    assert_eq!(
        effects
            .iter()
            .filter(|e| matches!(e, AppEffect::Disconnect(_)))
            .count(),
        1
    );
    assert!(app.tabs().is_empty());
    assert_eq!(app.focus(), FocusZone::Sidebar);
    assert!(!app.should_quit());

    let area = ratatui::layout::Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.render(area, &mut buf);
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            text.push_str(buf.cell((x, y)).unwrap().symbol());
        }
        text.push('\n');
    }
    assert!(text.contains("Select a connection to begin"), "{text}");
    assert!(text.contains("No open tabs"));
}

#[tokio::test]
async fn local_load_effect_uses_read_local_dir_with_hidden_system_flag() {
    // Sanity check that the same local reader used by the runtime respects
    // file contents and sorting; the runtime itself just forwards this result.
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("b.txt"), "b").unwrap();
    fs::create_dir(dir.path().join("dir")).unwrap();
    let items = read_local_dir(&dir.path().to_string_lossy(), true)
        .await
        .unwrap();
    assert_eq!(items[0].name, "dir");
    assert_eq!(items[1].name, "b.txt");
}

#[test]
fn sftp_hidden_command_updates_local_loader_and_system_file_policy() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    add_sftp_tab(&mut app, "s1", "/remote", "/home/me");
    let _ = app.take_effects();

    // `hidden on` toggles the state flag before the reload request is created.
    press(&mut app, plain(":"));
    for ch in "hidden on".chars() {
        press(
            &mut app,
            if ch == ' ' {
                plain("space")
            } else {
                plain(&ch.to_string())
            },
        );
    }
    press(&mut app, plain("enter"));
    assert!(
        app.tabs()
            .get("s1")
            .unwrap()
            .as_sftp()
            .unwrap()
            .state
            .show_system_files
    );
    let effects = app.take_effects();
    let AppEffect::ExecuteSftpPlan { plan, .. } = &effects[0] else {
        panic!("expected plan effect");
    };
    assert_eq!(*plan, rust_ssh::sftp::tab::SftpPlan::Hidden { show: true });

    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "s1".to_string(),
        outcome: CommandOutcome {
            ok: true,
            status: StatusMessage::new("System files: shown", StatusKind::Warning),
            reloads: vec![ReloadTarget::current(PanelSide::Local)],
            transfer_finished: false,
            transfer_id: None,
        },
    });
    let effects = app.take_effects();
    assert!(matches!(
        &effects[0],
        AppEffect::LoadLocal { request, .. } if !request.hide_system
    ));

    // `hidden off` flips it back and requests the hidden-system-files loader.
    for ch in "hidden off".chars() {
        press(
            &mut app,
            if ch == ' ' {
                plain("space")
            } else {
                plain(&ch.to_string())
            },
        );
    }
    press(&mut app, plain("enter"));
    assert!(
        !app.tabs()
            .get("s1")
            .unwrap()
            .as_sftp()
            .unwrap()
            .state
            .show_system_files
    );
    let effects = app.take_effects();
    assert!(matches!(&effects[0], AppEffect::ExecuteSftpPlan { .. }));
    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "s1".to_string(),
        outcome: CommandOutcome {
            ok: true,
            status: StatusMessage::new("System files: hidden", StatusKind::Warning),
            reloads: vec![ReloadTarget::current(PanelSide::Local)],
            transfer_finished: false,
            transfer_id: None,
        },
    });
    let effects = app.take_effects();
    assert!(matches!(
        &effects[0],
        AppEffect::LoadLocal { request, .. } if request.hide_system
    ));
}

#[test]
fn sftp_command_finished_for_closed_tab_is_ignored() {
    let clipboard = FakeClipboard::arc();
    let mut app = App::for_test(vec![], clipboard);
    app.set_status(StatusMessage::info("before"));
    app.handle_app_event(AppEvent::SftpCommandFinished {
        tab_id: "missing".to_string(),
        outcome: CommandOutcome {
            ok: true,
            status: StatusMessage::success("Uploaded: x"),
            reloads: vec![ReloadTarget::current(PanelSide::Remote)],
            transfer_finished: false,
            transfer_id: None,
        },
    });
    assert_eq!(app.status().text, "before");
    assert!(app.take_effects().is_empty());
}

#[test]
fn load_remote_request_type_is_constructible_for_api_users() {
    let req = LoadRemoteRequest {
        token: 1,
        path: "/x".to_string(),
    };
    assert_eq!(req.path, "/x");
}
