//! rust-ssh entry point: CLI parsing, file-only logging, terminal lifecycle,
//! and the async event loop driving the App.

use std::io::{self, IsTerminal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use rust_ssh::app::{system_clipboard, App, AppEffect, AppEvent, SftpReady};
use rust_ssh::logging::{
    default_level_from_debug_env, init_global_logger, io_preview_enabled_from_values, log_error,
    log_warn, LogLevel, ParsedLogLevel,
};
use rust_ssh::sftp::file_list::read_local_dir;
use rust_ssh::sftp::tab::{
    execute_plan, CompletionCandidate, ConfirmCallback, ExecContext, ProgressCallback, SftpPlan,
};
use rust_ssh::sftp::types::PanelSide;
use rust_ssh::ssh::auth::{build_connect_config, AuthOptions};
use rust_ssh::ssh::connection::{connect_sftp_client, spawn_terminal_session, SshEvent};
use rust_ssh::ssh::known_hosts::KnownHostsStore;
use rust_ssh::ssh::types::SshErrorKind;
use rust_ssh::storage::connections::ConnectionStore;
use rust_ssh::storage::migration::migrate_legacy_data_if_needed;
use rust_ssh::storage::paths;
use rust_ssh::types::ConnectionConfig;

#[derive(Parser, Debug)]
#[command(name = "rust-ssh", version, about = "A terminal SSH/SFTP client")]
struct Cli {
    /// Log level: trace, debug, info, warning, error, fatal
    #[arg(long = "log-level", value_name = "LEVEL", num_args = 0..=1, default_missing_value = "")]
    log_level: Option<String>,
}

fn resolve_log_level(cli_value: Option<&str>) -> ParsedLogLevel {
    match cli_value {
        None => ParsedLogLevel {
            level: default_level_from_debug_env(
                std::env::var("DEBUG")
                    .ok()
                    .filter(|v| !v.is_empty())
                    .as_deref(),
            ),
            warning: None,
        },
        Some("") => ParsedLogLevel {
            level: LogLevel::Info,
            warning: Some("Missing value for --log-level; using \"info\".".to_string()),
        },
        Some(raw) => match LogLevel::parse(raw) {
            Some(level) => ParsedLogLevel {
                level,
                warning: None,
            },
            None => ParsedLogLevel {
                level: LogLevel::Info,
                warning: Some(format!("Unknown log level \"{raw}\"; using \"info\".")),
            },
        },
    }
}

fn init_logging(parsed: &ParsedLogLevel) {
    let log_path = std::env::var_os("RUST_SSH_LOG_PATH")
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(paths::log_path);
    let io_preview = io_preview_enabled_from_values(
        std::env::var("RUST_SSH_LOG_IO").ok().as_deref(),
        std::env::var("SSH_CLI_LOG_IO").ok().as_deref(),
    );
    init_global_logger(log_path, parsed.level, io_preview);
    if let Some(warning) = &parsed.warning {
        log_warn("cli", warning);
    }
}

/// Restore the host terminal. Safe to call multiple times and from a panic
/// hook or Drop.
fn restore_terminal_best_effort() {
    let mut stdout = io::stdout();
    let _ = execute!(
        stdout,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let _ = disable_raw_mode();
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        if !io::stdout().is_terminal() {
            return Err(io::Error::other("stdout is not an interactive terminal"));
        }
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_best_effort();
    }
}

struct InputStop(Arc<AtomicBool>);

impl Drop for InputStop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Runtime context that executes `AppEffect`s and sends `AppEvent`s back.
struct RuntimeCtx {
    store: Arc<ConnectionStore>,
    known_hosts: Arc<KnownHostsStore>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    tasks: Vec<JoinHandle<()>>,
}

impl RuntimeCtx {
    fn push_task(&mut self, handle: JoinHandle<()>) {
        self.tasks.retain(|task| !task.is_finished());
        self.tasks.push(handle);
    }

    fn handle_effect(&mut self, effect: AppEffect) -> bool {
        match effect {
            AppEffect::Quit => true,
            AppEffect::Connect {
                tab_id,
                config,
                cols,
                rows,
            } => {
                let event_tx = self.event_tx.clone();
                let known_hosts = self.known_hosts.clone();
                let handle = tokio::spawn(async move {
                    let plan = match build_connect_config(&config, &AuthOptions::from_process()) {
                        Ok(plan) => plan,
                        Err(message) => {
                            let _ = event_tx.send(AppEvent::Ssh {
                                tab_id,
                                event: SshEvent::Error {
                                    kind: SshErrorKind::Other,
                                    message,
                                },
                            });
                            return;
                        }
                    };
                    let (ssh_handle, mut events) =
                        spawn_terminal_session(plan, known_hosts, cols, rows);
                    let _ = event_tx.send(AppEvent::SshHandleReady {
                        tab_id: tab_id.clone(),
                        handle: ssh_handle,
                    });
                    while let Some(event) = events.recv().await {
                        if event_tx
                            .send(AppEvent::Ssh {
                                tab_id: tab_id.clone(),
                                event,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                self.push_task(handle);
                false
            }
            AppEffect::Disconnect(handle) => {
                let task = tokio::spawn(async move {
                    handle.disconnect(Duration::from_secs(5)).await;
                });
                self.push_task(task);
                false
            }
            AppEffect::CloseSftp(client) => {
                let task = tokio::spawn(async move {
                    client.close().await;
                });
                self.push_task(task);
                false
            }
            AppEffect::OpenSftp {
                tab_id,
                origin_tab_id,
                config,
            } => {
                let event_tx = self.event_tx.clone();
                let known_hosts = self.known_hosts.clone();
                let store = self.store.clone();
                let local_path = paths::home_dir().to_string_lossy().to_string();
                let task = tokio::spawn(async move {
                    let result: Result<SftpReady, String> = async {
                        let resolved = store.with_credentials(&config, true)?;
                        let plan = build_connect_config(&resolved, &AuthOptions::from_process())?;
                        let client = connect_sftp_client(&plan, known_hosts)
                            .await
                            .map_err(|err| err.message)?;
                        let remote_home = client
                            .realpath(".")
                            .await
                            .unwrap_or_else(|_| "/".to_string());
                        Ok(SftpReady {
                            client,
                            remote_home,
                        })
                    }
                    .await;
                    let _ = event_tx.send(AppEvent::SftpConnectFinished {
                        tab_id,
                        origin_tab_id,
                        config,
                        local_path,
                        result,
                    });
                });
                self.push_task(task);
                false
            }
            AppEffect::LoadLocal { tab_id, request } => {
                let event_tx = self.event_tx.clone();
                let task = tokio::spawn(async move {
                    let result = read_local_dir(&request.path, request.hide_system).await;
                    let _ = event_tx.send(AppEvent::SftpLocalLoaded {
                        tab_id,
                        token: request.token,
                        path: request.path,
                        result,
                    });
                });
                self.push_task(task);
                false
            }
            AppEffect::LoadRemote {
                tab_id,
                request,
                client,
            } => {
                let event_tx = self.event_tx.clone();
                let task = tokio::spawn(async move {
                    let result = client.readdir(&request.path).await;
                    let _ = event_tx.send(AppEvent::SftpRemoteLoaded {
                        tab_id,
                        token: request.token,
                        path: request.path,
                        result,
                    });
                });
                self.push_task(task);
                false
            }
            AppEffect::CompletePath {
                tab_id,
                request,
                local_home: _,
                client,
            } => {
                let event_tx = self.event_tx.clone();
                let task = tokio::spawn(async move {
                    let result = match request.side {
                        PanelSide::Local => complete_local_directory(&request.directory).await,
                        PanelSide::Remote => {
                            complete_remote_directory(&client, &request.directory).await
                        }
                    };
                    let _ = event_tx.send(AppEvent::SftpCompletionFinished {
                        tab_id,
                        request_id: request.id,
                        result,
                    });
                });
                self.push_task(task);
                false
            }
            AppEffect::ExecuteSftpPlan {
                tab_id,
                plan,
                context,
                client,
            } => {
                let event_tx = self.event_tx.clone();
                let task = tokio::spawn(async move {
                    run_sftp_plan_task(tab_id, plan, context, client, event_tx).await;
                });
                self.push_task(task);
                false
            }
        }
    }

    /// Wait for shutdown cleanup tasks (each disconnect is already bounded by
    /// its own 5 second timeout; this is an overall safety net).
    async fn shutdown(&mut self, timeout: Duration) {
        let tasks = std::mem::take(&mut self.tasks);
        let _ = tokio::time::timeout(timeout, futures_util::future::join_all(tasks)).await;
    }
}

async fn complete_local_directory(directory: &str) -> Result<Vec<CompletionCandidate>, String> {
    let mut reader = tokio::fs::read_dir(directory)
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(entry) = reader.next_entry().await.map_err(|e| e.to_string())? {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "." || name == ".." {
            continue;
        }
        let is_directory = entry
            .file_type()
            .await
            .map(|ft| ft.is_dir())
            .unwrap_or(false);
        out.push(CompletionCandidate { name, is_directory });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

async fn complete_remote_directory(
    client: &rust_ssh::sftp::client::SftpClient,
    directory: &str,
) -> Result<Vec<CompletionCandidate>, String> {
    let items = client.readdir(directory).await?;
    Ok(items
        .into_iter()
        .map(|item| CompletionCandidate {
            name: item.name,
            is_directory: item.is_directory,
        })
        .collect())
}

async fn run_sftp_plan_task(
    tab_id: String,
    plan: SftpPlan,
    context: ExecContext,
    client: rust_ssh::sftp::client::SftpClient,
    event_tx: mpsc::UnboundedSender<AppEvent>,
) {
    let transfer_id = context.transfer_id;
    let progress_tx = event_tx.clone();
    let progress_tab = tab_id.clone();
    let last_emit: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let progress: ProgressCallback = Arc::new(move |transferred, total| {
        let Some(id) = transfer_id else {
            return;
        };
        let now = Instant::now();
        let mut last = last_emit.lock().unwrap_or_else(|e| e.into_inner());
        let should_emit =
            last.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_millis(100));
        if should_emit {
            *last = Some(now);
            let _ = progress_tx.send(AppEvent::SftpCommandProgress {
                tab_id: progress_tab.clone(),
                transfer_id: id,
                transferred,
                total,
            });
        }
    });

    let confirm_tx = event_tx.clone();
    let confirm: ConfirmCallback = Arc::new(move |request| {
        let tx = confirm_tx.clone();
        Box::pin(async move {
            let (responder, receiver) = oneshot::channel();
            if tx
                .send(AppEvent::ConfirmRequested { request, responder })
                .is_err()
            {
                return false;
            }
            receiver.await.unwrap_or(false)
        })
    });

    let outcome = execute_plan(plan, &client, &context, progress, confirm).await;
    let _ = event_tx.send(AppEvent::SftpCommandFinished { tab_id, outcome });
}

async fn run_tui(
    store: Arc<ConnectionStore>,
    known_hosts: Arc<KnownHostsStore>,
) -> Result<(), String> {
    let guard =
        TerminalGuard::enter().map_err(|e| format!("terminal initialization failed: {e}"))?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(|e| e.to_string())?;

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut app = App::new(Some(store.clone()), system_clipboard());
    if let Some(err) = app.idle_error() {
        log_warn("app", err);
    }

    let initial_size = terminal.size().map_err(|e| e.to_string())?;
    app.on_resize(initial_size.width, initial_size.height);

    let input_stop = Arc::new(AtomicBool::new(false));
    let _input_stop_guard = InputStop(input_stop.clone());
    {
        let input_stop = input_stop.clone();
        let event_tx = event_tx.clone();
        std::thread::Builder::new()
            .name("rust-ssh-input".to_string())
            .spawn(move || {
                while !input_stop.load(Ordering::SeqCst) {
                    match event::poll(Duration::from_millis(100)) {
                        Ok(true) => match event::read() {
                            Ok(ev) => {
                                if event_tx.send(AppEvent::Terminal(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        },
                        Ok(false) => {}
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;
    }

    let mut ctx = RuntimeCtx {
        store,
        known_hosts,
        event_tx: event_tx.clone(),
        tasks: Vec::new(),
    };

    let mut dirty = true;
    let mut quit = false;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    while !quit {
        if dirty {
            terminal
                .draw(|frame| app.draw(frame))
                .map_err(|e| e.to_string())?;
            dirty = false;
        }
        tokio::select! {
            biased;
            maybe_event = event_rx.recv() => {
                let Some(event) = maybe_event else { break; };
                app.handle_app_event(event);
                dirty = true;
            }
            _ = tick.tick() => {
                let before = app.status().clone();
                app.tick(Instant::now());
                if app.status() != &before {
                    dirty = true;
                }
            }
        }
        let effects = app.take_effects();
        if !effects.is_empty() {
            for effect in effects {
                if ctx.handle_effect(effect) {
                    quit = true;
                }
            }
            dirty = true;
        }
        if app.should_quit() {
            quit = true;
        }
    }

    input_stop.store(true, Ordering::SeqCst);
    ctx.shutdown(Duration::from_secs(5)).await;
    drop(terminal);
    drop(guard);
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let parsed = resolve_log_level(cli.log_level.as_deref());
    init_logging(&parsed);
    migrate_legacy_data_if_needed();

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal_best_effort();
        default_hook(info);
    }));

    let store = Arc::new(ConnectionStore::with_defaults());
    let known_hosts = Arc::new(KnownHostsStore::with_default_path());
    match run_tui(store, known_hosts).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            log_error("main", &err);
            eprintln!("rust-ssh: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

// Keep ConnectionConfig referenced for documentation/type inference in tests
// that compile the binary target alongside the library.
#[allow(dead_code)]
fn _config_type_hint(_: Option<ConnectionConfig>) {}
