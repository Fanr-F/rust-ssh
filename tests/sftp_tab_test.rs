use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

use rust_ssh::sftp::client::{SftpBackend, SftpClient};
use rust_ssh::sftp::tab::{
    exec_context_for_state, execute_plan, format_transfer_progress, plan_command, CommandOutcome,
    CompletionCandidate, CompletionStart, ConfirmCallback, ExecContext, ProgressCallback,
    ReloadTarget, SftpPlan, SftpState, TransferDirection, CMD_HISTORY_LIMIT, HELP_LINE_DEFAULT,
    HELP_LINE_TRANSFER,
};
use rust_ssh::sftp::types::{FileItem, PanelSide, RemoteEntry, RemoteMeta};
use rust_ssh::types::{StatusKind, StatusMessage};
use rust_ssh::ui::confirm_dialog::ConfirmRequest;

// ---------------------------------------------------------------------------
// In-memory backend for executor tests
// ---------------------------------------------------------------------------

struct FakeReader {
    data: Vec<u8>,
    pos: usize,
}

impl AsyncRead for FakeReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let n = (self.data.len() - self.pos).min(buf.remaining());
        let start = self.pos;
        let chunk = self.data[start..start + n].to_vec();
        buf.put_slice(&chunk);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

struct FakeWriter {
    path: String,
    backend: FakeBackend,
    data: Vec<u8>,
}

impl AsyncWrite for FakeWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.data.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let data = std::mem::take(&mut self.data);
        self.backend
            .files
            .lock()
            .unwrap()
            .insert(self.path.clone(), data);
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct FakeInner {
    stats: Mutex<HashMap<String, RemoteMeta>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    meta_ops: Mutex<Vec<String>>,
    removed: Mutex<Vec<String>>,
    renamed: Mutex<Vec<(String, String)>>,
}

#[derive(Clone, Default)]
struct FakeBackend {
    inner: Arc<FakeInner>,
}

impl std::ops::Deref for FakeBackend {
    type Target = FakeInner;
    fn deref(&self) -> &FakeInner {
        &self.inner
    }
}

impl FakeBackend {
    fn client(&self) -> SftpClient {
        SftpClient::new(Arc::new(self.clone()))
    }

    fn add_dir(&self, path: &str) {
        self.stats.lock().unwrap().insert(
            path.to_string(),
            RemoteMeta {
                is_dir: true,
                is_file: false,
                is_symlink: false,
                size: 0,
                mode: 0,
                mtime: 0,
            },
        );
    }

    fn add_file(&self, path: &str, data: &[u8]) {
        self.stats.lock().unwrap().insert(
            path.to_string(),
            RemoteMeta {
                is_dir: false,
                is_file: true,
                is_symlink: false,
                size: data.len() as u64,
                mode: 0,
                mtime: 0,
            },
        );
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), data.to_vec());
    }
}

#[async_trait]
impl SftpBackend for FakeBackend {
    async fn realpath(&self, _path: &str) -> Result<String, String> {
        Ok("/home/me".to_string())
    }
    async fn read_dir(&self, _path: &str) -> Result<Vec<RemoteEntry>, String> {
        Ok(Vec::new())
    }
    async fn stat(&self, path: &str) -> Result<RemoteMeta, String> {
        self.stats
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))
    }
    async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.meta_ops.lock().unwrap().push(format!("mkdir:{path}"));
        self.add_dir(path);
        Ok(())
    }
    async fn rmdir(&self, path: &str) -> Result<(), String> {
        self.meta_ops.lock().unwrap().push(format!("rmdir:{path}"));
        self.removed.lock().unwrap().push(path.to_string());
        Ok(())
    }
    async fn unlink(&self, path: &str) -> Result<(), String> {
        self.removed.lock().unwrap().push(path.to_string());
        self.files.lock().unwrap().remove(path);
        Ok(())
    }
    async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.renamed
            .lock()
            .unwrap()
            .push((old_path.to_string(), new_path.to_string()));
        Ok(())
    }
    async fn open_read(&self, path: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, String> {
        let data = self
            .files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))?;
        Ok(Box::new(FakeReader { data, pos: 0 }))
    }
    async fn open_write(&self, path: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>, String> {
        Ok(Box::new(FakeWriter {
            path: path.to_string(),
            backend: self.clone(),
            data: Vec::new(),
        }))
    }
    async fn close(&self) {}
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn file_item(name: &str, size: u64) -> FileItem {
    FileItem::file(name, size)
}

fn dir_item(name: &str) -> FileItem {
    FileItem::directory(name)
}

fn no_progress() -> ProgressCallback {
    Arc::new(|_, _| {})
}

fn confirm_with(result: bool, captured: Arc<Mutex<Vec<ConfirmRequest>>>) -> ConfirmCallback {
    Arc::new(move |request| {
        captured.lock().unwrap().push(request);
        let result = result;
        Box::pin(async move { result })
    })
}

fn ctx(
    state: &SftpState,
    local_home: &str,
    cancel: CancellationToken,
    transfer_id: Option<u64>,
) -> ExecContext {
    let mut ctx = exec_context_for_state(state, local_home, cancel);
    ctx.transfer_id = transfer_id;
    ctx
}

async fn run_plan(
    state: &SftpState,
    command: &str,
    local_home: &str,
    client: &SftpClient,
    cancel: CancellationToken,
    confirm: ConfirmCallback,
) -> CommandOutcome {
    let plan = plan_command(state, command, local_home);
    let ctx = ctx(state, local_home, cancel, None);
    execute_plan(plan, client, &ctx, no_progress(), confirm).await
}

// ---------------------------------------------------------------------------
// Pure state tests
// ---------------------------------------------------------------------------

#[test]
fn formats_transfer_progress() {
    assert_eq!(
        format_transfer_progress("Uploading a.txt", 512, 1024),
        "Uploading a.txt 50% (512B/1.0K)"
    );
    assert_eq!(
        format_transfer_progress("Downloading b", 2048, 1024),
        "Downloading b 100% (2.0K/1.0K)"
    );
    assert_eq!(
        format_transfer_progress("Downloading b", 300, 0),
        "Downloading b (300B)"
    );
    assert_eq!(
        format_transfer_progress("Uploading z", 0, 0),
        "Uploading z (0B)"
    );
}

#[test]
fn panel_selection_clamps_and_keeps_selection_visible() {
    let mut state = SftpState::new("/local", "/remote");
    state.remote.items = (0..10).map(|i| file_item(&format!("f{i}"), i)).collect();
    state.remote.viewport_height = 4;
    state.remote.ensure_visible();

    assert!(state.move_selection(5));
    assert_eq!(state.remote.selected_index, 5);
    assert_eq!(state.remote.scroll_offset, 2);
    assert!(state.move_selection(100));
    assert_eq!(state.remote.selected_index, 9);
    assert_eq!(state.remote.scroll_offset, 6);
    assert!(!state.move_selection(1));
    assert!(state.move_selection(-100));
    assert_eq!(state.remote.selected_index, 0);
    assert_eq!(state.remote.scroll_offset, 0);
    assert_eq!(state.remote.page_step(), 3);
    state.remote.viewport_height = 1;
    assert_eq!(state.remote.page_step(), 1);
    state.remote.viewport_height = 0;
    assert_eq!(state.remote.page_step(), 1);

    // Empty list ignores movement.
    state.local.items.clear();
    state.active_side = PanelSide::Local;
    assert!(!state.move_selection(1));
    assert_eq!(state.local.selected_index, 0);
}

#[test]
fn switch_panel_toggles_and_sets_status() {
    let mut state = SftpState::new("l", "r");
    assert_eq!(state.active_side, PanelSide::Remote);
    state.switch_panel();
    assert_eq!(state.active_side, PanelSide::Local);
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Panel: Local")
    );
    state.switch_panel();
    assert_eq!(state.active_side, PanelSide::Remote);
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Panel: Remote")
    );
}

#[test]
fn local_and_remote_navigation_computes_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let nested = root.join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();

    let mut state = SftpState::new(root.to_string_lossy(), "/home/me");
    state.local.current_path = nested.to_string_lossy().to_string();
    state.local.items = vec![dir_item("child"), file_item("file.txt", 1)];
    state.active_side = PanelSide::Local;
    state.local.selected_index = 0;
    let (side, path) = state.enter_selected().unwrap();
    assert_eq!(side, PanelSide::Local);
    assert_eq!(std::path::PathBuf::from(&path), nested.join("child"));
    assert!(state.take_status().unwrap().text.starts_with("Entering "));

    state.local.selected_index = 1;
    assert!(
        state.enter_selected().is_none(),
        "files do nothing on Enter"
    );

    state.local.current_path = nested.to_string_lossy().to_string();
    let (side, parent) = state.go_parent().unwrap();
    assert_eq!(side, PanelSide::Local);
    assert_eq!(std::path::PathBuf::from(parent), root.join("a"));
    assert!(state.take_status().unwrap().text.starts_with("Going to "));

    state.active_side = PanelSide::Remote;
    state.remote.current_path = "/home/me/docs".to_string();
    state.remote.items = vec![dir_item("sub"), file_item("x", 1)];
    state.remote.selected_index = 0;
    assert_eq!(
        state.enter_selected(),
        Some((PanelSide::Remote, "/home/me/docs/sub".to_string()))
    );
    state.remote.current_path = "/home/me".to_string();
    assert_eq!(
        state.go_parent(),
        Some((PanelSide::Remote, "/home".to_string()))
    );
    state.remote.current_path = "/".to_string();
    assert!(state.go_parent().is_none());
}

#[test]
fn local_go_parent_at_root_returns_none() {
    let mut state = SftpState::new("C:\\", "/");
    state.active_side = PanelSide::Local;
    state.local.current_path = if cfg!(windows) {
        "C:\\".to_string()
    } else {
        "/".to_string()
    };
    assert!(state.go_parent().is_none());
}

#[test]
fn refresh_respects_ttl_force_and_expands_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().to_string_lossy().to_string();
    let mut state = SftpState::new(&local, "~").with_remote_home("/home/me");
    let t0 = Instant::now();

    let (local_req, remote_req) = state.begin_refresh(false, t0).unwrap();
    assert_eq!(local_req.token, 1);
    // Windows system files are hidden by default, so the loader is asked to
    // hide them.
    assert!(local_req.hide_system);
    assert_eq!(std::path::PathBuf::from(&local_req.path), tmp.path());
    assert_eq!(remote_req.token, 1);
    assert_eq!(remote_req.path, "/home/me");

    assert!(state
        .begin_refresh(false, t0 + Duration::from_millis(500))
        .is_none());
    assert!(state
        .begin_refresh(false, t0 + Duration::from_millis(1999))
        .is_none());
    assert!(state
        .begin_refresh(false, t0 + Duration::from_secs(2))
        .is_some());
    assert!(state
        .begin_refresh(true, t0 + Duration::from_secs(2))
        .is_some());

    state.show_system_files = true;
    let local_req = state.begin_load_local(None);
    assert!(!local_req.hide_system);
    assert_eq!(local_req.token, 4);
}

#[test]
fn stale_load_generations_are_ignored_and_errors_reported() {
    let mut state = SftpState::new("/start", "/remote");
    let first = state.begin_load_local(Some("/old"));
    let second = state.begin_load_local(Some("/new"));
    assert!(!state.apply_local_load(first.token, "/old", Ok(vec![file_item("stale", 1)])));
    assert!(state.local.items.is_empty());

    assert!(state.apply_local_load(second.token, "/new", Ok(vec![file_item("fresh", 1)])));
    assert_eq!(state.local.current_path, "/new");
    assert_eq!(state.local.items[0].name, "fresh");
    state.local.selected_index = 0;

    let remote_req = state.begin_load_remote(Some("/home/me/docs"));
    assert!(!state.apply_remote_load(
        remote_req.token,
        "/home/me/docs",
        Err("permission denied".to_string())
    ));
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::error("Error: permission denied")
    );
    assert_ne!(state.remote.current_path, "/home/me/docs");

    let remote_req = state.begin_load_remote(Some("/home/me/docs"));
    assert!(state.apply_remote_load(
        remote_req.token,
        "/home/me/docs",
        Ok(vec![dir_item("sub"), file_item("a.txt", 3)])
    ));
    assert_eq!(state.remote.current_path, "/home/me/docs");
    assert_eq!(state.remote.items.len(), 2);
}

#[test]
fn command_line_editing_moves_cursor_and_inserts_unicode() {
    let mut state = SftpState::new("l", "r");
    state.enter_command_mode(Some("abc"));
    assert!(state.cmd_mode);
    assert_eq!(state.take_status().unwrap(), StatusMessage::info("> abc_"));
    state.cmd_left();
    assert_eq!(state.cmd_cursor, 2);
    state.cmd_insert_text("X");
    assert_eq!(state.cmd_buffer, "abXc");
    assert_eq!(state.cmd_cursor, 3);
    state.cmd_backspace();
    assert_eq!(state.cmd_buffer, "abc");
    assert_eq!(state.cmd_cursor, 2);
    state.cmd_home();
    assert_eq!(state.cmd_cursor, 0);
    state.cmd_right();
    assert_eq!(state.cmd_cursor, 1);
    state.cmd_insert_text("中文");
    assert_eq!(state.cmd_buffer, "a中文bc");
    assert_eq!(state.cmd_cursor, 3);
    state.cmd_backspace();
    assert_eq!(state.cmd_buffer, "a中bc");
    assert_eq!(state.cmd_cursor, 2);
    state.cmd_end();
    assert_eq!(state.cmd_cursor, 4);
    state.cmd_backspace();
    assert_eq!(state.cmd_buffer, "a中b");

    state.exit_command_mode();
    assert!(!state.cmd_mode);
    assert!(state.cmd_buffer.is_empty());
    assert_eq!(state.take_status().unwrap(), StatusMessage::info("Ready"));
}

#[test]
fn command_history_is_bounded_and_navigates_with_up_down() {
    let mut state = SftpState::new("l", "r");
    for i in 0..(CMD_HISTORY_LIMIT + 5) {
        state.enter_command_mode(None);
        state.cmd_insert_text(&format!("cmd {i}"));
        assert_eq!(
            state.take_command_to_execute().as_deref(),
            Some(format!("cmd {i}").as_str())
        );
    }
    assert_eq!(state.cmd_history.len(), CMD_HISTORY_LIMIT);
    assert_eq!(state.cmd_history[0], "cmd 5");
    assert_eq!(
        state.cmd_history[CMD_HISTORY_LIMIT - 1],
        format!("cmd {}", CMD_HISTORY_LIMIT + 4)
    );

    state.enter_command_mode(None);
    state.cmd_history_prev();
    assert_eq!(state.cmd_buffer, format!("cmd {}", CMD_HISTORY_LIMIT + 4));
    state.cmd_history_prev();
    assert_eq!(state.cmd_buffer, format!("cmd {}", CMD_HISTORY_LIMIT + 3));
    state.cmd_history_next();
    assert_eq!(state.cmd_buffer, format!("cmd {}", CMD_HISTORY_LIMIT + 4));
    state.cmd_history_next();
    assert_eq!(state.cmd_buffer, "");
    // Already at the newest draft: further Down stays empty.
    state.cmd_history_next();
    assert_eq!(state.cmd_buffer, "");
}

#[test]
fn executing_keeps_command_mode_and_history_only_records_non_empty() {
    let mut state = SftpState::new("l", "r");
    state.enter_command_mode(None);
    assert_eq!(state.take_command_to_execute(), None);
    assert!(state.cmd_mode);
    assert!(state.cmd_history.is_empty());

    state.cmd_insert_text("  refresh  ");
    assert_eq!(state.take_command_to_execute().as_deref(), Some("refresh"));
    assert!(state.cmd_mode);
    assert!(state.cmd_buffer.is_empty());
    assert_eq!(state.cmd_cursor, 0);
    assert_eq!(state.cmd_history, vec!["refresh".to_string()]);
}

#[test]
fn prefill_upload_and_download_fill_command_line_without_executing() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().to_string_lossy().to_string();
    let mut state = SftpState::new(&local, "/remote");

    // Nothing selected -> warning.
    assert!(!state.prefill_upload());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::warning("Select a file in Local panel first")
    );
    assert!(!state.prefill_download());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::warning("Select a file in Remote panel first")
    );

    // Directories are not pre-filled.
    state.local.items = vec![dir_item("docs")];
    state.local.selected_index = 0;
    assert!(!state.prefill_upload());

    state.local.items = vec![file_item("a.txt", 1)];
    assert!(state.prefill_upload());
    assert!(state.cmd_mode);
    let expected_local = std::path::PathBuf::from(&local).join("a.txt");
    assert_eq!(
        state.cmd_buffer,
        format!("upload {} /remote/a.txt", expected_local.to_string_lossy())
    );
    assert!(!state.cmd_history.iter().any(|c| c.starts_with("upload")));

    state.exit_command_mode();
    state.remote.items = vec![file_item("b.txt", 2)];
    assert!(state.prefill_download());
    let expected_local = std::path::PathBuf::from(&local).join("b.txt");
    assert_eq!(
        state.cmd_buffer,
        format!(
            "download /remote/b.txt {}",
            expected_local.to_string_lossy()
        )
    );
}

#[test]
fn completion_completes_command_names_synchronously() {
    let mut state = SftpState::new("l", "/remote");
    state.enter_command_mode(Some("m"));
    assert_eq!(state.start_completion(), CompletionStart::Handled);
    assert_eq!(state.cmd_buffer, "m");
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Candidates: mkdir, mv")
    );

    state.enter_command_mode(Some("down"));
    assert_eq!(state.start_completion(), CompletionStart::Handled);
    assert_eq!(state.cmd_buffer, "download ");
    assert_eq!(state.cmd_cursor, 9);
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("> download _")
    );

    state.enter_command_mode(Some("nope"));
    assert_eq!(state.start_completion(), CompletionStart::Handled);
    assert_eq!(state.cmd_buffer, "nope");
}

#[test]
fn completion_path_requests_choose_side_by_command_and_argument() {
    let mut state = SftpState::new("/local", "/remote");
    state.active_side = PanelSide::Remote;

    state.enter_command_mode(Some("upload fi"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path completion");
    };
    assert_eq!(req.side, PanelSide::Local);
    assert_eq!(req.directory, "/local");
    assert_eq!(req.prefix, "fi");
    assert_eq!(req.token_prefix, "");
    assert_eq!(req.parts, vec!["upload", "fi"]);

    state.enter_command_mode(Some("upload file.txt "));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path completion for destination");
    };
    assert_eq!(req.side, PanelSide::Remote);
    assert_eq!(req.directory, "/remote");
    assert_eq!(req.prefix, "");

    state.enter_command_mode(Some("download do"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path completion");
    };
    assert_eq!(req.side, PanelSide::Remote);

    state.enter_command_mode(Some("download /remote/a.txt lo"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path completion");
    };
    assert_eq!(req.side, PanelSide::Local);
    assert_eq!(req.directory, "/local");
    assert_eq!(req.prefix, "lo");

    // Other commands complete on the active panel.
    state.enter_command_mode(Some("cd sub/"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path completion");
    };
    assert_eq!(req.side, PanelSide::Remote);
    assert_eq!(req.directory, "/remote/sub");
    assert_eq!(req.prefix, "");
    assert_eq!(req.token_prefix, "sub/");
}

#[test]
fn completion_applies_unique_and_common_prefix_candidates() {
    let mut state = SftpState::new("/local", "/remote");

    // Unique file: add trailing space.
    state.enter_command_mode(Some("upload re"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    assert!(state.apply_completion(
        req.id,
        Ok(vec![
            CompletionCandidate {
                name: "report.txt".to_string(),
                is_directory: false,
            },
            CompletionCandidate {
                name: "zeta.txt".to_string(),
                is_directory: false,
            },
        ])
    ));
    assert_eq!(state.cmd_buffer, "upload report.txt ");
    assert_eq!(state.cmd_cursor, state.cmd_buffer.chars().count());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("> upload report.txt _")
    );

    // Unique directory: add separator.
    state.enter_command_mode(Some("upload do"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    state.apply_completion(
        req.id,
        Ok(vec![CompletionCandidate {
            name: "docs".to_string(),
            is_directory: true,
        }]),
    );
    let expected = format!("upload docs{}{}", std::path::MAIN_SEPARATOR, "");
    assert_eq!(state.cmd_buffer, expected);

    // Multiple candidates: extend to common prefix and report candidates.
    state.enter_command_mode(Some("upload rep"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    state.apply_completion(
        req.id,
        Ok(vec![
            CompletionCandidate {
                name: "report-a.txt".to_string(),
                is_directory: false,
            },
            CompletionCandidate {
                name: "report-b.txt".to_string(),
                is_directory: false,
            },
            CompletionCandidate {
                name: "reps.txt".to_string(),
                is_directory: false,
            },
        ]),
    );
    assert_eq!(state.cmd_buffer, "upload rep");
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Candidates: report-a.txt  report-b.txt  reps.txt")
    );

    state.enter_command_mode(Some("upload rep"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    state.apply_completion(
        req.id,
        Ok(vec![
            CompletionCandidate {
                name: "report-a.txt".to_string(),
                is_directory: false,
            },
            CompletionCandidate {
                name: "report-b.txt".to_string(),
                is_directory: false,
            },
        ]),
    );
    assert_eq!(state.cmd_buffer, "upload report-");
    assert_eq!(state.cmd_cursor, "upload report-".chars().count());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Candidates: report-a.txt  report-b.txt")
    );

    // Directory candidates in the status preview carry a trailing slash.
    state.enter_command_mode(Some("upload r"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    state.apply_completion(
        req.id,
        Ok(vec![
            CompletionCandidate {
                name: "release".to_string(),
                is_directory: true,
            },
            CompletionCandidate {
                name: "reports".to_string(),
                is_directory: true,
            },
        ]),
    );
    assert_eq!(state.cmd_buffer, "upload re");
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("Candidates: release/  reports/")
    );
}

#[test]
fn stale_or_invalidated_completion_results_are_ignored() {
    let mut state = SftpState::new("/local", "/remote");
    state.enter_command_mode(Some("upload fi"));
    let CompletionStart::Path(req) = state.start_completion() else {
        panic!("expected path request");
    };
    // Typing invalidates the pending request.
    state.cmd_insert_text("l");
    assert!(!state.apply_completion(
        req.id,
        Ok(vec![CompletionCandidate {
            name: "file.txt".to_string(),
            is_directory: false,
        }])
    ));
    assert_eq!(state.cmd_buffer, "upload fil");

    // Wrong request id is ignored.
    let CompletionStart::Path(req2) = state.start_completion() else {
        panic!("expected path request");
    };
    assert!(!state.apply_completion(req2.id + 99, Ok(vec![])));
    assert_eq!(state.cmd_buffer, "upload fil");

    // No matching candidates just restores the command status.
    let CompletionStart::Path(req3) = state.start_completion() else {
        panic!("expected path request");
    };
    assert!(state.apply_completion(req3.id, Ok(vec![])));
    assert_eq!(state.cmd_buffer, "upload fil");
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::info("> upload fil_")
    );

    // Backend errors are consumed without touching the buffer.
    let CompletionStart::Path(req4) = state.start_completion() else {
        panic!("expected path request");
    };
    assert!(state.apply_completion(req4.id, Err("readdir failed".to_string())));
    assert_eq!(state.cmd_buffer, "upload fil");
}

// ---------------------------------------------------------------------------
// Command planning tests
// ---------------------------------------------------------------------------

#[test]
fn plan_upload_and_download_resolve_paths_and_report_usage_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().to_string_lossy().to_string();
    let mut state = SftpState::new(&local, "/home/me").with_remote_home("/home/me");

    let plan = plan_command(&state, "upload a.txt", &local);
    assert_eq!(
        plan,
        SftpPlan::Upload {
            local_path: std::path::PathBuf::from(&local)
                .join("a.txt")
                .to_string_lossy()
                .to_string(),
            remote_path: "/home/me/a.txt".to_string(),
            raw_dest: None,
            file_name: "a.txt".to_string(),
        }
    );

    let plan = plan_command(&state, "upload \"my file.txt\" docs/", &local);
    let SftpPlan::Upload {
        remote_path,
        raw_dest,
        file_name,
        ..
    } = plan
    else {
        panic!("expected upload");
    };
    assert_eq!(remote_path, "/home/me/docs/my file.txt");
    assert_eq!(raw_dest.as_deref(), Some("docs/"));
    assert_eq!(file_name, "my file.txt");

    // Tilde in remote destination expands against remote home.
    let plan = plan_command(&state, "upload a.txt ~/inbox/", &local);
    let SftpPlan::Upload { remote_path, .. } = plan else {
        panic!("expected upload");
    };
    assert_eq!(remote_path, "/home/me/inbox/a.txt");

    // Download: remote relative path resolves against remote cwd, local dest
    // against local cwd; `~` on each side expands with the matching home.
    state.remote.current_path = "/srv/data".to_string();
    let plan = plan_command(&state, "download file.bin", &local);
    assert_eq!(
        plan,
        SftpPlan::Download {
            remote_path: "/srv/data/file.bin".to_string(),
            local_path: std::path::PathBuf::from(&local)
                .join("file.bin")
                .to_string_lossy()
                .to_string(),
            raw_dest: None,
            file_name: "file.bin".to_string(),
        }
    );
    let plan = plan_command(&state, "download ~/notes.txt saved.txt", &local);
    let SftpPlan::Download {
        remote_path,
        local_path,
        raw_dest,
        ..
    } = plan
    else {
        panic!("expected download");
    };
    assert_eq!(remote_path, "/home/me/notes.txt");
    assert_eq!(
        std::path::PathBuf::from(local_path),
        tmp.path().join("saved.txt")
    );
    assert_eq!(raw_dest.as_deref(), Some("saved.txt"));

    for (cmd, expected) in [
        ("upload", "Usage: upload <local_path> [remote_path]"),
        ("download", "Usage: download <remote_path> [local_path]"),
    ] {
        match plan_command(&state, cmd, &local) {
            SftpPlan::Status { status } => {
                assert_eq!(status.text, expected);
                assert_eq!(status.kind, StatusKind::Error);
            }
            other => panic!("expected status for {cmd}, got {other:?}"),
        }
    }
}

#[test]
fn plan_mkdir_rm_mv_cd_hidden_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().to_string_lossy().to_string();
    let mut state = SftpState::new(&local, "/work").with_remote_home("/home/me");

    assert_eq!(
        plan_command(&state, "mkdir logs", &local),
        SftpPlan::Mkdir {
            side: PanelSide::Remote,
            target: "/work/logs".to_string(),
            display_name: "logs".to_string(),
        }
    );
    state.active_side = PanelSide::Local;
    assert_eq!(
        plan_command(&state, "mkdir cache", &local),
        SftpPlan::Mkdir {
            side: PanelSide::Local,
            target: tmp.path().join("cache").to_string_lossy().to_string(),
            display_name: "cache".to_string(),
        }
    );

    // rm without selection.
    match plan_command(&state, "rm", &local) {
        SftpPlan::Status { status } => assert_eq!(status.text, "Nothing selected"),
        other => panic!("expected status, got {other:?}"),
    }
    // rm with multiple args.
    match plan_command(&state, "rm a b", &local) {
        SftpPlan::Status { status } => assert_eq!(status.text, "Usage: rm [path]"),
        other => panic!("expected status, got {other:?}"),
    }
    state.active_side = PanelSide::Remote;
    state.remote.items = vec![dir_item("docs"), file_item("a.txt", 1)];
    state.remote.selected_index = 1;
    assert_eq!(
        plan_command(&state, "rm", &local),
        SftpPlan::Delete {
            side: PanelSide::Remote,
            path: "/work/a.txt".to_string(),
            name: "a.txt".to_string(),
            is_dir_hint: Some(false),
        }
    );
    assert_eq!(
        plan_command(&state, "rm \"sub dir\"", &local),
        SftpPlan::Delete {
            side: PanelSide::Remote,
            path: "/work/sub dir".to_string(),
            name: "sub dir".to_string(),
            is_dir_hint: None,
        }
    );

    assert_eq!(
        plan_command(&state, "mv a.txt b.txt", &local),
        SftpPlan::Move {
            side: PanelSide::Remote,
            old_path: "/work/a.txt".to_string(),
            old_name: "a.txt".to_string(),
            new_path: "/work/b.txt".to_string(),
            dst_trailing: false,
        }
    );
    match plan_command(&state, "mv onlyone", &local) {
        SftpPlan::Status { status } => assert_eq!(status.text, "Usage: mv <src> <dst>"),
        other => panic!("expected status, got {other:?}"),
    }
    let SftpPlan::Move { dst_trailing, .. } = plan_command(&state, "mv a dir/", &local) else {
        panic!("expected move");
    };
    assert!(
        dst_trailing,
        "trailing separator should mark a directory target"
    );

    assert_eq!(
        plan_command(&state, "cd ~/docs", &local),
        SftpPlan::ChangeDir {
            side: PanelSide::Remote,
            target: "/home/me/docs".to_string(),
        }
    );
    assert_eq!(
        plan_command(&state, "cd ../other", &local),
        SftpPlan::ChangeDir {
            side: PanelSide::Remote,
            target: "/other".to_string(),
        }
    );
    match plan_command(&state, "cd", &local) {
        SftpPlan::Status { status } => assert_eq!(status.text, "Usage: cd <path>"),
        other => panic!("expected status, got {other:?}"),
    }
    state.active_side = PanelSide::Local;
    let SftpPlan::ChangeDir { target, .. } = plan_command(&state, "cd sub", &local) else {
        panic!("expected cd");
    };
    assert_eq!(std::path::PathBuf::from(target), tmp.path().join("sub"));

    assert_eq!(plan_command(&state, "refresh", &local), SftpPlan::Refresh);
    assert_eq!(
        plan_command(&state, "hidden", &local),
        SftpPlan::Hidden { show: true }
    );
    assert_eq!(
        plan_command(&state, "hidden on", &local),
        SftpPlan::Hidden { show: true }
    );
    assert_eq!(
        plan_command(&state, "hidden off", &local),
        SftpPlan::Hidden { show: false }
    );
    assert_eq!(
        plan_command(&state, "hidden whatever", &local),
        SftpPlan::Hidden { show: true }
    );
    match plan_command(&state, "bogus arg", &local) {
        SftpPlan::Status { status } => {
            assert_eq!(status.text, "Unknown command: bogus");
            assert_eq!(status.kind, StatusKind::Error);
        }
        other => panic!("expected status, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Executor tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn executor_upload_commits_and_reloads_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("a.txt"), "payload").unwrap();
    let backend = FakeBackend::default();
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/home/me");
    state.begin_transfer(TransferDirection::Upload, "a.txt");
    let (transfer_id, cancel) = {
        let t = state.transfer.as_ref().unwrap();
        (t.id, t.cancel.clone())
    };
    state.transfer.as_mut().unwrap().cancel = cancel.clone();

    let plan = plan_command(&state, "upload a.txt", &local_home);
    let progress_calls = Arc::new(AtomicUsize::new(0));
    let progress: ProgressCallback = {
        let calls = progress_calls.clone();
        Arc::new(move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
        })
    };
    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = execute_plan(
        plan,
        &client,
        &ctx(&state, &local_home, cancel, Some(transfer_id)),
        progress,
        confirm_with(true, confirms),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(outcome.status, StatusMessage::success("Uploaded: a.txt"));
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Remote)]
    );
    assert!(outcome.transfer_finished);
    assert_eq!(outcome.transfer_id, Some(transfer_id));
    assert!(progress_calls.load(Ordering::SeqCst) > 0);
    assert_eq!(
        backend
            .files
            .lock()
            .unwrap()
            .get("/home/me/a.txt")
            .map(Vec::as_slice),
        Some(b"payload".as_slice())
    );
    state.apply_command_outcome(&outcome);
    assert!(!state.is_transferring());
    assert_eq!(state.take_status().unwrap().text, "Uploaded: a.txt");
    assert_eq!(state.helper_line(), HELP_LINE_DEFAULT);
}

#[tokio::test]
async fn executor_upload_into_existing_directory_without_trailing_slash() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("a.txt"), "payload").unwrap();
    let backend = FakeBackend::default();
    backend.add_dir("/home/me/docs");
    let client = backend.client();
    let state = SftpState::new(&local_home, "/home/me");
    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_plan(
        &state,
        "upload a.txt docs",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, confirms),
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.status);
    assert!(backend
        .files
        .lock()
        .unwrap()
        .contains_key("/home/me/docs/a.txt"));
}

#[tokio::test]
async fn executor_upload_cancelled_reports_and_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("a.txt"), "payload").unwrap();
    let backend = FakeBackend::default();
    let client = backend.client();
    let state = SftpState::new(&local_home, "/home/me");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = execute_plan(
        plan_command(&state, "upload a.txt", &local_home),
        &client,
        &ctx(&state, &local_home, cancel, Some(7)),
        no_progress(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::warning("Upload cancelled: a.txt")
    );
    assert_eq!(outcome.transfer_id, Some(7));
    assert!(!backend.files.lock().unwrap().contains_key("/home/me/a.txt"));
}

#[tokio::test]
async fn executor_download_writes_local_file_and_handles_directory_dest() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    backend.add_file("/remote/a.txt", b"downloaded");
    let client = backend.client();
    let state = SftpState::new(&local_home, "/remote");

    let outcome = run_plan(
        &state,
        "download a.txt",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.status);
    assert_eq!(outcome.status, StatusMessage::success("Downloaded: a.txt"));
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Local)]
    );
    assert!(outcome.transfer_finished);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "downloaded"
    );

    let inbox = tmp.path().join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    let outcome = run_plan(
        &state,
        "download /remote/a.txt inbox",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.status);
    assert_eq!(
        std::fs::read_to_string(inbox.join("a.txt")).unwrap(),
        "downloaded"
    );
}

#[tokio::test]
async fn executor_download_cancelled_reports_and_leaves_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    backend.add_file("/remote/a.txt", b"data");
    let client = backend.client();
    let state = SftpState::new(&local_home, "/remote");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcome = execute_plan(
        plan_command(&state, "download a.txt", &local_home),
        &client,
        &ctx(&state, &local_home, cancel, Some(9)),
        no_progress(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert_eq!(
        outcome.status,
        StatusMessage::warning("Download cancelled: a.txt")
    );
    assert!(!tmp.path().join("a.txt").exists());
    assert_eq!(outcome.transfer_id, Some(9));
}

#[tokio::test]
async fn executor_mkdir_create_and_failure_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/work");
    let outcome = run_plan(
        &state,
        "mkdir logs",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(outcome.status, StatusMessage::success("Created: logs"));
    assert_eq!(
        backend.meta_ops.lock().unwrap().as_slice(),
        &["mkdir:/work/logs"]
    );
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Remote)]
    );

    state.active_side = PanelSide::Local;
    let outcome = run_plan(
        &state,
        "mkdir local-new",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert!(tmp.path().join("local-new").is_dir());
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Local)]
    );

    // Creating the same directory again fails with a readable status.
    let outcome = run_plan(
        &state,
        "mkdir local-new",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert!(outcome.status.text.starts_with("Mkdir failed: "));
    assert_eq!(outcome.status.kind, StatusKind::Error);
}

#[tokio::test]
async fn executor_rm_asks_confirmation_and_respects_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    backend.add_file("/work/a.txt", b"x");
    backend.add_dir("/work/empty-dir");
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/work");
    state.remote.items = vec![dir_item("empty-dir"), file_item("a.txt", 1)];
    state.remote.selected_index = 1;

    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_plan(
        &state,
        "rm",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(false, confirms.clone()),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(outcome.status, StatusMessage::warning("Delete cancelled"));
    assert!(backend.removed.lock().unwrap().is_empty());
    let captured = confirms.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].title, "Delete remote item");
    assert_eq!(
        captured[0].message,
        "Delete file \"a.txt\"? This cannot be undone."
    );
    assert_eq!(captured[0].confirm_label, "Delete");
    assert!(captured[0].danger);

    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_plan(
        &state,
        "rm",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, confirms),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(outcome.status, StatusMessage::success("Deleted: a.txt"));
    assert_eq!(backend.removed.lock().unwrap().as_slice(), &["/work/a.txt"]);
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Remote)]
    );

    // Explicit directory path: determined asynchronously, message mentions it.
    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_plan(
        &state,
        "rm empty-dir",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, confirms.clone()),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(outcome.status, StatusMessage::success("Deleted: empty-dir"));
    let captured = confirms.lock().unwrap().clone();
    assert_eq!(
        captured[0].message,
        "Delete directory \"empty-dir\"? The directory must be empty. This cannot be undone."
    );
    assert!(backend
        .meta_ops
        .lock()
        .unwrap()
        .contains(&"rmdir:/work/empty-dir".to_string()));

    // Missing explicit path reports rm failed.
    let outcome = run_plan(
        &state,
        "rm nope",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert!(outcome.status.text.starts_with("rm failed: "));
}

#[tokio::test]
async fn executor_rm_local_file_and_missing_target() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("delete-me.txt"), "x").unwrap();
    let backend = FakeBackend::default();
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/work");
    state.active_side = PanelSide::Local;
    state.local.items = vec![file_item("delete-me.txt", 1)];
    let confirms = Arc::new(Mutex::new(Vec::new()));
    let outcome = run_plan(
        &state,
        "rm",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, confirms.clone()),
    )
    .await;
    assert!(outcome.ok);
    assert!(!tmp.path().join("delete-me.txt").exists());
    assert_eq!(confirms.lock().unwrap()[0].title, "Delete local item");
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Local)]
    );

    let outcome = run_plan(
        &state,
        "rm missing.txt",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert!(outcome.status.text.starts_with("rm failed: "));
}

#[tokio::test]
async fn executor_mv_handles_directories_self_nesting_and_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    backend.add_dir("/work/dest");
    backend.add_file("/work/a.txt", b"x");
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/work");
    state.remote.current_path = "/work".to_string();

    // Move into an existing directory without trailing slash.
    let outcome = run_plan(
        &state,
        "mv a.txt dest",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.status);
    assert_eq!(
        backend.renamed.lock().unwrap().as_slice(),
        &[("/work/a.txt".to_string(), "/work/dest/a.txt".to_string())]
    );
    assert_eq!(
        outcome.status,
        StatusMessage::success("Moved: a.txt → a.txt")
    );
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Remote)]
    );

    // Rename in place.
    let outcome = run_plan(
        &state,
        "mv a.txt b.txt",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::success("Moved: a.txt → b.txt")
    );

    let outcome = run_plan(
        &state,
        "mv a.txt a.txt",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::error("Source and destination are the same")
    );

    let outcome = run_plan(
        &state,
        "mv dir dir/sub",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::error("Cannot move a directory into itself")
    );

    let outcome = run_plan(
        &state,
        "mv a.txt a.txt/",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::error("Cannot move a directory into itself")
    );

    let SftpPlan::Status { status } = plan_command(&state, "mv only", &local_home) else {
        panic!("expected usage status");
    };
    assert_eq!(status.text, "Usage: mv <src> <dst>");
}

#[tokio::test]
async fn executor_cd_validates_target_and_requests_reloads() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    backend.add_dir("/work/docs");
    let client = backend.client();
    let mut state = SftpState::new(&local_home, "/work");

    let outcome = run_plan(
        &state,
        "cd docs",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::success("Changed to: /work/docs")
    );
    assert_eq!(
        outcome.reloads,
        vec![
            ReloadTarget::at(PanelSide::Remote, "/work/docs"),
            ReloadTarget::current(PanelSide::Local)
        ]
    );

    let outcome = run_plan(
        &state,
        "cd ~/docs",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert!(outcome.status.text.starts_with("cd failed: "));

    // Local cd: file -> not a directory; directory -> success.
    state.active_side = PanelSide::Local;
    std::fs::write(tmp.path().join("file.txt"), "x").unwrap();
    let outcome = run_plan(
        &state,
        "cd file.txt",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(!outcome.ok);
    assert_eq!(outcome.status.text, "cd failed: Not a directory");

    std::fs::create_dir(tmp.path().join("local-sub")).unwrap();
    let outcome = run_plan(
        &state,
        "cd local-sub",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    let expected = tmp.path().join("local-sub").to_string_lossy().to_string();
    assert_eq!(
        outcome.status,
        StatusMessage::success(format!("Changed to: {expected}"))
    );
    assert_eq!(
        outcome.reloads,
        vec![
            ReloadTarget::at(PanelSide::Local, expected),
            ReloadTarget::current(PanelSide::Remote)
        ]
    );
}

#[tokio::test]
async fn executor_refresh_and_hidden() {
    let tmp = tempfile::tempdir().unwrap();
    let local_home = tmp.path().to_string_lossy().to_string();
    let backend = FakeBackend::default();
    let client = backend.client();
    let state = SftpState::new(&local_home, "/work");

    let outcome = run_plan(
        &state,
        "refresh",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(outcome.status, StatusMessage::success("Refreshed"));
    assert_eq!(
        outcome.reloads,
        vec![
            ReloadTarget::current(PanelSide::Local),
            ReloadTarget::current(PanelSide::Remote)
        ]
    );

    let outcome = run_plan(
        &state,
        "hidden off",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert!(outcome.ok);
    assert_eq!(
        outcome.status,
        StatusMessage::new("System files: hidden", StatusKind::Warning)
    );
    assert_eq!(
        outcome.reloads,
        vec![ReloadTarget::current(PanelSide::Local)]
    );

    let outcome = run_plan(
        &state,
        "hidden",
        &local_home,
        &client,
        CancellationToken::new(),
        confirm_with(true, Arc::new(Mutex::new(Vec::new()))),
    )
    .await;
    assert_eq!(outcome.status.text, "System files: shown");
}

#[test]
fn only_one_transfer_runs_and_cancel_updates_status_and_helper_line() {
    let mut state = SftpState::new("l", "r");
    assert_eq!(state.helper_line(), HELP_LINE_DEFAULT);
    let (id, cancel) = state
        .begin_transfer(TransferDirection::Upload, "a.txt")
        .unwrap();
    assert!(state.is_transferring());
    assert_eq!(state.helper_line(), HELP_LINE_TRANSFER);
    assert_eq!(state.transfer.as_ref().unwrap().label, "Uploading a.txt");

    assert!(state
        .begin_transfer(TransferDirection::Download, "b.txt")
        .is_none());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::warning("Another transfer is running — press Esc to cancel it")
    );

    assert!(state.update_transfer_progress(id, 512, 1024));
    assert!(!state.update_transfer_progress(id + 100, 1, 2));
    assert_eq!(state.transfer.as_ref().unwrap().transferred, 512);

    assert!(state.cancel_transfer());
    assert!(cancel.is_cancelled());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::warning("Cancelling transfer...")
    );
    assert!(
        state.is_transferring(),
        "transfer stays active until cleanup finishes"
    );

    assert!(state.finish_transfer(id));
    assert!(!state.is_transferring());
    assert!(!state.finish_transfer(id));
    assert!(!state.cancel_transfer());
    assert_eq!(state.helper_line(), HELP_LINE_DEFAULT);

    // Applying a finished transfer outcome also clears the state.
    let (id2, _) = state
        .begin_transfer(TransferDirection::Download, "b.txt")
        .unwrap();
    let outcome = CommandOutcome {
        ok: true,
        status: StatusMessage::success("Downloaded: b.txt"),
        reloads: Vec::new(),
        transfer_finished: true,
        transfer_id: Some(id2),
    };
    state.apply_command_outcome(&outcome);
    assert!(!state.is_transferring());
    assert_eq!(
        state.take_status().unwrap(),
        StatusMessage::success("Downloaded: b.txt")
    );
}

#[test]
fn destroy_cancels_transfer_invalidates_loads_and_disables_updates() {
    let mut state = SftpState::new("l", "r");
    let (_id, cancel) = state
        .begin_transfer(TransferDirection::Upload, "a.txt")
        .unwrap();
    let pending = state.begin_load_local(None);
    state.destroy();
    assert!(cancel.is_cancelled());
    assert!(state.destroyed);
    assert!(!state.apply_local_load(pending.token, "/x", Ok(vec![])));
    let refused = state.begin_load_remote(None);
    assert!(!state.apply_remote_load(refused.token, "/r", Ok(vec![])));
}
