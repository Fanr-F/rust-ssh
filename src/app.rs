//! Application state machine, key routing, mouse handling, and rendering.
//!
//! The App is synchronous: background I/O is represented as `AppEffect`s that
//! the runtime (or tests) consumes, and results return as `AppEvent`s.

pub mod clipboard;
pub mod tab_manager;
pub mod tab_navigation;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::Frame;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::app::clipboard::{
    copy_to_clipboard, handle_read_outcome, ClipboardOps, SystemClipboard,
};
use crate::keymap::{
    find_binding, normalize_key, raw_key_from_crossterm, scopes_for_context, ActionId, FocusZone,
    KeyContext, Lang, NormalizedKey, RawKey, Scope, TabKind as KeyTabKind,
};
use crate::logging::{log_debug, log_warn};
use crate::sftp::client::SftpClient;
use crate::sftp::file_list::format_size;
use crate::sftp::tab::{
    exec_context_for_state, format_transfer_progress, plan_command, CommandOutcome,
    CompletionCandidate, CompletionRequest, ExecContext, LoadLocalRequest, LoadRemoteRequest,
    ReloadTarget, SftpPlan, SftpState, TransferDirection,
};
use crate::sftp::types::{FileItem, PanelSide};
use crate::ssh::connection::{SshEvent, SshHandle};
use crate::ssh::types::SshConnectionState;
use crate::storage::connections::{ConnectionStore, ConnectionUpdate};
use crate::storage::paths;
use crate::terminal::input::{encode_key, encode_paste, page_key_route, scroll_step, PageRoute};
use crate::terminal::render::Selection;
use crate::types::{now_iso, ConnectionConfig, StatusKind, StatusMessage};
use crate::ui::confirm_dialog::{render_confirm_dialog, ConfirmHitAreas, ConfirmRequest};
use crate::ui::connection_form::{draw_connection_form, FormFocus, FormHitAreas, FormModal};
use crate::ui::divider::{clamp_sidebar_width, draw_divider, DEFAULT_SIDEBAR_WIDTH};
use crate::ui::help_popup::{draw_help_popup, HelpState};
use crate::ui::sftp_view::draw_sftp_view;
use crate::ui::status_bar::draw_status_bar;
use crate::ui::tab_bar::{draw_tab_bar, TabBarItem};
use crate::ui::terminal_panel::{draw_idle_panel, draw_terminal_panel, TerminalPanelParams};
use crate::ui::toolbar::{draw_toolbar, ToolbarAction, ToolbarHit};
use crate::ui::CanvasWidget;

pub use tab_manager::{RemovedTab, SftpTab, Tab, TabKind, TabManager, TerminalTab};

const DOUBLE_CLICK_MS: u64 = 300;
pub const STATUS_CLEAR_MS: u64 = 6000;

/// Effects emitted by the App and executed by the runtime / tests.
#[allow(clippy::large_enum_variant)]
pub enum AppEffect {
    Connect {
        tab_id: String,
        config: ConnectionConfig,
        cols: u16,
        rows: u16,
    },
    Disconnect(SshHandle),
    OpenSftp {
        tab_id: String,
        origin_tab_id: String,
        config: ConnectionConfig,
    },
    CloseSftp(SftpClient),
    LoadLocal {
        tab_id: String,
        request: LoadLocalRequest,
    },
    LoadRemote {
        tab_id: String,
        request: LoadRemoteRequest,
        client: SftpClient,
    },
    CompletePath {
        tab_id: String,
        request: CompletionRequest,
        local_home: String,
        client: SftpClient,
    },
    ExecuteSftpPlan {
        tab_id: String,
        plan: SftpPlan,
        context: ExecContext,
        client: SftpClient,
    },
    Quit,
}

/// Result delivered when an SFTP connection attempt finishes.
pub struct SftpReady {
    pub client: SftpClient,
    pub remote_home: String,
}

impl std::fmt::Debug for AppEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppEffect::Connect { tab_id, .. } => write!(f, "Connect({tab_id})"),
            AppEffect::Disconnect(_) => f.write_str("Disconnect"),
            AppEffect::OpenSftp { tab_id, .. } => write!(f, "OpenSftp({tab_id})"),
            AppEffect::CloseSftp(_) => f.write_str("CloseSftp"),
            AppEffect::LoadLocal { tab_id, request } => {
                write!(f, "LoadLocal({tab_id}, {})", request.path)
            }
            AppEffect::LoadRemote {
                tab_id, request, ..
            } => {
                write!(f, "LoadRemote({tab_id}, {})", request.path)
            }
            AppEffect::CompletePath {
                tab_id, request, ..
            } => {
                write!(f, "CompletePath({tab_id}, {})", request.directory)
            }
            AppEffect::ExecuteSftpPlan { tab_id, plan, .. } => {
                write!(f, "ExecuteSftpPlan({tab_id}, {plan:?})")
            }
            AppEffect::Quit => f.write_str("Quit"),
        }
    }
}

/// Events delivered back to the App from background tasks and the terminal.
#[allow(clippy::large_enum_variant)]
pub enum AppEvent {
    Ssh {
        tab_id: String,
        event: SshEvent,
    },
    SshHandleReady {
        tab_id: String,
        handle: SshHandle,
    },
    SftpConnectFinished {
        tab_id: String,
        origin_tab_id: String,
        config: ConnectionConfig,
        local_path: String,
        result: Result<SftpReady, String>,
    },
    SftpLocalLoaded {
        tab_id: String,
        token: u64,
        path: String,
        result: Result<Vec<FileItem>, String>,
    },
    SftpRemoteLoaded {
        tab_id: String,
        token: u64,
        path: String,
        result: Result<Vec<FileItem>, String>,
    },
    SftpCompletionFinished {
        tab_id: String,
        request_id: u64,
        result: Result<Vec<CompletionCandidate>, String>,
    },
    SftpCommandProgress {
        tab_id: String,
        transfer_id: u64,
        transferred: u64,
        total: u64,
    },
    SftpCommandFinished {
        tab_id: String,
        outcome: CommandOutcome,
    },
    ConfirmRequested {
        request: ConfirmRequest,
        responder: oneshot::Sender<bool>,
    },
    Tick,
    Terminal(crossterm::event::Event),
}

enum ConfirmAction {
    DeleteConnection { id: String, name: String },
    DeleteFromForm { id: String, name: String },
    Responder(oneshot::Sender<bool>),
}

struct ConfirmModal {
    request: ConfirmRequest,
    /// 0 = Cancel, 1 = Confirm. Cancel is focused by default.
    focused: usize,
    action: ConfirmAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClickTarget {
    SidebarItem(usize),
    Tab(String),
    SftpItem(PanelSide, usize),
}

/// The whole TUI application state.
pub struct App {
    store: Option<Arc<ConnectionStore>>,
    clipboard: Arc<dyn ClipboardOps>,
    home_dir: PathBuf,
    connections: Vec<ConnectionConfig>,
    selected_connection: usize,
    live_connections: HashSet<String>,
    tabs: TabManager,
    focus: FocusZone,
    sidebar_width: u16,
    sidebar_scroll: usize,
    form: Option<FormModal>,
    confirm: Option<ConfirmModal>,
    help: Option<HelpState>,
    status: StatusMessage,
    status_set_at: Instant,
    idle_error: Option<String>,
    effects: Vec<AppEffect>,
    should_quit: bool,
    viewport: (u16, u16),
    // Render-derived hit regions.
    sidebar_rect: Rect,
    divider_rect: Rect,
    last_terminal_area: Rect,
    sftp_tab_area: Rect,
    sftp_local_area: Rect,
    sftp_remote_area: Rect,
    toolbar_hits: Vec<ToolbarHit>,
    tab_hits: Vec<(String, Rect)>,
    form_hits: FormHitAreas,
    confirm_hits: ConfirmHitAreas,
    help_rect: Rect,
    // Mouse interaction state.
    last_click: Option<(ClickTarget, Instant)>,
    divider_drag: Option<(u16, u16)>,
    terminal_drag: Option<(Selection, Selection)>,
    help_drag: Option<(u16, u16)>,
    form_eye_held: bool,
    form_mouse_drag: Option<(FormFocus, usize)>,
    // Transfer speed sampling.
    progress_sample: Option<(Instant, u64)>,
}

impl App {
    pub fn new(store: Option<Arc<ConnectionStore>>, clipboard: Arc<dyn ClipboardOps>) -> Self {
        let mut app = Self::base(store, clipboard);
        if let Some(store) = &app.store {
            match store.get_all() {
                Ok(connections) => {
                    app.connections = connections;
                    app.selected_connection = 0;
                }
                Err(err) => {
                    let message = format!("Could not load connections: {err}");
                    app.idle_error = Some(message.clone());
                    app.set_status(StatusMessage::error(message));
                }
            }
        }
        app
    }

    pub fn for_test(connections: Vec<ConnectionConfig>, clipboard: Arc<dyn ClipboardOps>) -> Self {
        let mut app = Self::base(None, clipboard);
        app.connections = connections;
        app.selected_connection = 0;
        app
    }

    fn base(store: Option<Arc<ConnectionStore>>, clipboard: Arc<dyn ClipboardOps>) -> Self {
        Self {
            store,
            clipboard,
            home_dir: paths::home_dir(),
            connections: Vec::new(),
            selected_connection: 0,
            live_connections: HashSet::new(),
            tabs: TabManager::new(),
            focus: FocusZone::Sidebar,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_scroll: 0,
            form: None,
            confirm: None,
            help: None,
            status: StatusMessage::info("Ready"),
            status_set_at: Instant::now(),
            idle_error: None,
            effects: Vec::new(),
            should_quit: false,
            viewport: (100, 30),
            sidebar_rect: Rect::default(),
            divider_rect: Rect::default(),
            last_terminal_area: Rect::default(),
            sftp_tab_area: Rect::default(),
            sftp_local_area: Rect::default(),
            sftp_remote_area: Rect::default(),
            toolbar_hits: Vec::new(),
            tab_hits: Vec::new(),
            form_hits: FormHitAreas::default(),
            confirm_hits: ConfirmHitAreas::default(),
            help_rect: Rect::default(),
            last_click: None,
            divider_drag: None,
            terminal_drag: None,
            help_drag: None,
            form_eye_held: false,
            form_mouse_drag: None,
            progress_sample: None,
        }
    }

    // ------------------------------------------------------------------
    // Test / integration accessors
    // ------------------------------------------------------------------

    pub fn set_home_dir(&mut self, home_dir: impl Into<PathBuf>) {
        self.home_dir = home_dir.into();
    }

    pub fn home_dir(&self) -> &std::path::Path {
        &self.home_dir
    }

    pub fn connections(&self) -> &[ConnectionConfig] {
        &self.connections
    }

    pub fn selected_connection_index(&self) -> usize {
        self.selected_connection
    }

    pub fn tabs(&self) -> &TabManager {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut TabManager {
        &mut self.tabs
    }

    pub fn focus(&self) -> FocusZone {
        self.focus
    }

    pub fn status(&self) -> &StatusMessage {
        &self.status
    }

    pub fn idle_error(&self) -> Option<&str> {
        self.idle_error.as_deref()
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn help_state(&self) -> Option<&HelpState> {
        self.help.as_ref()
    }

    pub fn confirm_open(&self) -> bool {
        self.confirm.is_some()
    }

    pub fn form(&self) -> Option<&FormModal> {
        self.form.as_ref()
    }

    pub fn form_mut(&mut self) -> Option<&mut FormModal> {
        self.form.as_mut()
    }

    pub fn take_effects(&mut self) -> Vec<AppEffect> {
        std::mem::take(&mut self.effects)
    }

    pub fn clipboard(&self) -> Arc<dyn ClipboardOps> {
        self.clipboard.clone()
    }

    pub fn sidebar_width(&self) -> u16 {
        self.sidebar_width
    }

    pub fn sidebar_scroll_offset(&self) -> usize {
        self.sidebar_scroll
    }

    pub fn idle_error_mut(&mut self) -> &mut Option<String> {
        &mut self.idle_error
    }

    // ------------------------------------------------------------------
    // Status / focus helpers
    // ------------------------------------------------------------------

    pub fn set_status(&mut self, status: StatusMessage) {
        self.status = status;
        self.status_set_at = Instant::now();
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if self.status.text != "Ready"
            && self.status.kind != StatusKind::Error
            && now.saturating_duration_since(self.status_set_at)
                >= Duration::from_millis(STATUS_CLEAR_MS)
        {
            self.status = StatusMessage::info("Ready");
            self.status_set_at = now;
            true
        } else {
            false
        }
    }

    fn refresh_live_connections(&mut self) {
        let mut live = HashSet::new();
        for tab in self.tabs.tabs() {
            match tab {
                Tab::Terminal(t) => {
                    if t.state == SshConnectionState::Connected {
                        live.insert(t.config.id.clone());
                    }
                }
                Tab::Sftp(t) => {
                    if !t.state.destroyed {
                        live.insert(t.config.id.clone());
                    }
                }
            }
        }
        self.live_connections = live;
    }

    fn focus_content(&mut self) {
        self.focus = match self.tabs.active() {
            Some(Tab::Sftp(_)) => FocusZone::Sftp,
            _ => FocusZone::Terminal,
        };
    }

    pub fn terminal_grid_size(viewport: (u16, u16), sidebar_width: u16) -> (u16, u16) {
        let width = if viewport.0 == 0 { 100 } else { viewport.0 };
        let height = if viewport.1 == 0 { 30 } else { viewport.1 };
        let right_width = width.saturating_sub(sidebar_width.saturating_add(1));
        let cols = right_width.saturating_sub(2).max(20);
        let content_height = height.saturating_sub(3);
        let rows = content_height.saturating_sub(2).max(5);
        (cols, rows)
    }

    fn selected_connection(&self) -> Option<&ConnectionConfig> {
        self.connections.get(self.selected_connection)
    }

    fn build_key_context(&self) -> KeyContext {
        let active = self.tabs.active();
        let (sftp_cmd_mode, sftp_transferring) = match active {
            Some(Tab::Sftp(tab)) => (tab.state.cmd_mode, tab.state.is_transferring()),
            _ => (false, false),
        };
        KeyContext {
            focus: self.focus,
            help_open: self.help.is_some(),
            form_open: self.form.is_some(),
            confirm_open: self.confirm.is_some(),
            sftp_cmd_mode,
            sftp_transferring,
            form_field: self
                .form
                .as_ref()
                .map(FormModal::form_field_index)
                .unwrap_or(-1),
            active_tab_type: active.map(|tab| match tab.kind() {
                TabKind::Terminal => KeyTabKind::Terminal,
                TabKind::Sftp => KeyTabKind::Sftp,
            }),
        }
    }

    // ------------------------------------------------------------------
    // Key handling
    // ------------------------------------------------------------------

    pub fn handle_key_event(&mut self, event: &crossterm::event::KeyEvent) {
        if event.kind == crossterm::event::KeyEventKind::Release {
            return;
        }
        let raw = raw_key_from_crossterm(event);
        self.handle_key(raw);
    }

    pub fn handle_key(&mut self, raw: RawKey) {
        let key = normalize_key(&raw);
        let ctx = self.build_key_context();
        for &scope in scopes_for_context(&ctx) {
            if let Some(binding) = find_binding(scope, &key, &ctx) {
                let id = binding.id;
                self.dispatch_action(scope, id, &key);
                return;
            }
        }
        // No binding matched.
        if self.help.is_some() || self.confirm.is_some() {
            return;
        }
        if self.form.is_some() {
            if let Some(form) = self.form.as_mut() {
                form.handle_unmatched_key(&key);
            }
            return;
        }
        match self.focus {
            FocusZone::Terminal => self.send_key_to_terminal(&key),
            FocusZone::Sftp => self.handle_sftp_unmatched_key(&key),
            FocusZone::Sidebar => {}
        }
    }

    fn dispatch_action(&mut self, scope: Scope, id: ActionId, key: &NormalizedKey) {
        match id {
            // system
            ActionId::AppQuit => self.request_quit(),
            ActionId::HelpToggle => self.toggle_help(),
            // global
            ActionId::TabPrev => self.cycle_tab(false),
            ActionId::TabNext => self.cycle_tab(true),
            ActionId::TabGoto => self.goto_tab_from_key(&key.name),
            ActionId::SftpOpen => self.open_sftp_tab(),
            ActionId::FocusSidebar => self.focus = FocusZone::Sidebar,
            ActionId::FocusTerminal => self.focus_content(),
            // sidebar
            ActionId::SidebarUp => self.select_connection_delta(-1),
            ActionId::SidebarDown => self.select_connection_delta(1),
            ActionId::SidebarConnect => self.connect_selected(),
            ActionId::SidebarAdd => self.open_form(None),
            ActionId::SidebarEdit => self.edit_selected(),
            ActionId::SidebarDelete => self.delete_selected(),
            // terminal
            ActionId::TerminalPageUp => self.handle_terminal_page(true, key),
            ActionId::TerminalPageDown => self.handle_terminal_page(false, key),
            // sftp
            ActionId::SftpCancelTransfer
            | ActionId::SftpCmdExecute
            | ActionId::SftpCmdCancel
            | ActionId::SftpCmdHistoryPrev
            | ActionId::SftpCmdHistoryNext
            | ActionId::SftpCmdBackspace
            | ActionId::SftpCmdLeft
            | ActionId::SftpCmdRight
            | ActionId::SftpCmdHome
            | ActionId::SftpCmdEnd
            | ActionId::SftpCmdComplete
            | ActionId::SftpPageUp
            | ActionId::SftpPageDown
            | ActionId::SftpSwitchPanel
            | ActionId::SftpUp
            | ActionId::SftpDown
            | ActionId::SftpEnter
            | ActionId::SftpParent
            | ActionId::SftpCommandMode
            | ActionId::SftpPrefillUpload
            | ActionId::SftpPrefillDownload => self.handle_sftp_binding(id),
            // form
            ActionId::FormCancel
            | ActionId::FormSubmit
            | ActionId::FormDelete
            | ActionId::FormNextField
            | ActionId::FormPrevField
            | ActionId::FormFocusNext
            | ActionId::FormFocusPrev
            | ActionId::FormAuthKey
            | ActionId::FormAuthPassword => self.handle_form_binding(id),
            // confirm
            ActionId::ConfirmCancel
            | ActionId::ConfirmConfirm
            | ActionId::ConfirmNext
            | ActionId::ConfirmPrev => self.handle_confirm_binding(id),
            // help
            ActionId::HelpClose => self.help = None,
            ActionId::HelpScrollUp => {
                if let Some(help) = self.help.as_mut() {
                    help.scroll_up(1);
                }
            }
            ActionId::HelpPageUp => {
                if let Some(help) = self.help.as_mut() {
                    help.scroll_up(10);
                }
            }
            ActionId::HelpScrollDown => {
                if let Some(help) = self.help.as_mut() {
                    help.scroll_down(1);
                }
            }
            ActionId::HelpPageDown => {
                if let Some(help) = self.help.as_mut() {
                    help.scroll_down(10);
                }
            }
            ActionId::TabClose => {
                if let Some(id) = self.tabs.active_id().map(str::to_string) {
                    self.close_tab(&id);
                }
            }
        }
        let _ = scope;
    }

    fn toggle_help(&mut self) {
        if self.help.is_some() {
            self.help = None;
        } else {
            self.help = Some(HelpState::new(Lang::En));
        }
    }

    fn request_quit(&mut self) {
        if self.should_quit {
            return;
        }
        self.should_quit = true;
        for tab in self.tabs.clear() {
            match tab {
                Tab::Terminal(mut tab) => {
                    if let Some(ssh) = tab.ssh.take() {
                        self.effects.push(AppEffect::Disconnect(ssh));
                    }
                }
                Tab::Sftp(mut tab) => {
                    tab.state.destroy();
                    self.effects.push(AppEffect::CloseSftp(tab.client.clone()));
                }
            }
        }
        self.live_connections.clear();
        self.effects.push(AppEffect::Quit);
    }

    // ------------------------------------------------------------------
    // Sidebar actions
    // ------------------------------------------------------------------

    fn sidebar_area(&self) -> Rect {
        Rect::new(
            0,
            0,
            self.sidebar_width,
            self.viewport.1.saturating_sub(2).max(2),
        )
    }

    fn ensure_sidebar_selection_visible(&mut self) {
        let area = self.sidebar_area();
        crate::ui::sidebar::ensure_item_visible(
            area,
            self.selected_connection,
            self.connections.len(),
            &mut self.sidebar_scroll,
        );
    }

    fn select_connection_delta(&mut self, delta: i64) {
        if self.connections.is_empty() {
            return;
        }
        let last = self.connections.len().saturating_sub(1) as i64;
        let next = (self.selected_connection as i64 + delta).clamp(0, last) as usize;
        self.selected_connection = next;
        self.ensure_sidebar_selection_visible();
    }

    fn edit_selected(&mut self) {
        let Some(connection) = self.selected_connection().cloned() else {
            return;
        };
        self.open_form(Some(connection));
    }

    fn delete_selected(&mut self) {
        let Some(connection) = self.selected_connection().cloned() else {
            return;
        };
        let request = ConfirmRequest::new(
            "Delete connection",
            format!(
                "Delete \"{}\" ({}@{})? This cannot be undone.",
                connection.name, connection.username, connection.host
            ),
        )
        .confirm_label("Delete")
        .danger(true);
        self.open_confirm(
            request,
            ConfirmAction::DeleteConnection {
                id: connection.id,
                name: connection.name,
            },
        );
    }

    fn open_confirm(&mut self, request: ConfirmRequest, action: ConfirmAction) {
        if self.confirm.is_some() {
            if let ConfirmAction::Responder(tx) = action {
                let _ = tx.send(false);
            }
            return;
        }
        self.confirm = Some(ConfirmModal {
            request,
            focused: 0,
            action,
        });
    }

    fn handle_confirm_binding(&mut self, id: ActionId) {
        match id {
            ActionId::ConfirmCancel => self.resolve_confirm(false),
            ActionId::ConfirmConfirm => {
                let focused = self.confirm.as_ref().map(|c| c.focused).unwrap_or(0);
                self.resolve_confirm(focused == 1);
            }
            ActionId::ConfirmNext | ActionId::ConfirmPrev => {
                if let Some(confirm) = self.confirm.as_mut() {
                    confirm.focused = (confirm.focused + 1) % 2;
                }
            }
            _ => {}
        }
    }

    fn resolve_confirm(&mut self, confirmed: bool) {
        let Some(modal) = self.confirm.take() else {
            return;
        };
        match modal.action {
            ConfirmAction::Responder(tx) => {
                let _ = tx.send(confirmed);
            }
            ConfirmAction::DeleteConnection { id, name } => {
                if confirmed {
                    self.perform_delete_connection(&id, &name);
                }
            }
            ConfirmAction::DeleteFromForm { id, name } => {
                if confirmed {
                    if self.perform_delete_connection(&id, &name) {
                        self.close_form();
                    }
                } else if let Some(form) = self.form.as_mut() {
                    form.deleting = false;
                }
            }
        }
    }

    fn perform_delete_connection(&mut self, id: &str, name: &str) -> bool {
        if let Some(store) = &self.store {
            if let Err(err) = store.remove(id) {
                self.set_status(StatusMessage::error(format!("Delete failed: {err}")));
                log_warn("app", &format!("Delete failed: {err}"));
                return false;
            }
            let preferred = self
                .connections
                .get(self.selected_connection.saturating_sub(1))
                .map(|c| c.id.clone());
            if let Err(err) = self.reload_connections(preferred.as_deref()) {
                self.set_status(StatusMessage::error(format!("Delete failed: {err}")));
                return false;
            }
        } else {
            self.connections.retain(|c| c.id != id);
            if self.selected_connection >= self.connections.len() {
                self.selected_connection = self.connections.len().saturating_sub(1);
            }
            self.ensure_sidebar_selection_visible();
        }
        self.set_status(StatusMessage::success(format!("Deleted: {name}")));
        true
    }

    fn reload_connections(&mut self, preferred_id: Option<&str>) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let connections = store.get_all()?;
        let current_id = self
            .connections
            .get(self.selected_connection)
            .map(|c| c.id.clone());
        let previous_index = self.selected_connection;
        self.connections = connections;
        let target_id = preferred_id.map(str::to_string).or(current_id);
        if let Some(id) = target_id.and_then(|id| self.connections.iter().position(|c| c.id == id))
        {
            self.selected_connection = id;
        } else {
            self.selected_connection = previous_index.min(self.connections.len().saturating_sub(1));
        }
        self.ensure_sidebar_selection_visible();
        Ok(())
    }

    // ------------------------------------------------------------------
    // Connection + tabs
    // ------------------------------------------------------------------

    fn connect_selected(&mut self) {
        let Some(connection) = self.selected_connection().cloned() else {
            return;
        };
        self.start_connect(connection);
    }

    fn start_connect(&mut self, connection: ConnectionConfig) {
        let resolved = if let Some(store) = &self.store {
            match store.with_credentials(&connection, true) {
                Ok(config) => config,
                Err(message) => {
                    if self.tabs.is_empty() {
                        self.idle_error = Some(message.clone());
                    }
                    self.set_status(StatusMessage::error(format!(
                        "Connection failed: {message}"
                    )));
                    return;
                }
            }
        } else {
            if connection.auth_type == crate::types::AuthType::Password
                && connection.password.is_none()
            {
                let message = format!("No password is stored for \"{}\"", connection.name);
                if self.tabs.is_empty() {
                    self.idle_error = Some(message.clone());
                }
                self.set_status(StatusMessage::error(format!(
                    "Connection failed: {message}"
                )));
                return;
            }
            connection.clone()
        };

        self.idle_error = None;
        let (cols, rows) = Self::terminal_grid_size(self.viewport, self.sidebar_width);
        let tab_id = format!("tab-{}", Uuid::new_v4());
        let tab = TerminalTab::new(tab_id.clone(), connection.clone(), rows, cols);
        self.tabs.add(Tab::Terminal(tab));
        self.tabs.set_active(&tab_id);
        self.focus = FocusZone::Terminal;
        self.refresh_live_connections();
        self.set_status(StatusMessage::info(format!(
            "Connecting to {}...",
            connection.host
        )));
        self.effects.push(AppEffect::Connect {
            tab_id,
            config: resolved,
            cols,
            rows,
        });
    }

    fn open_sftp_tab(&mut self) {
        let Some(active_id) = self.tabs.active_id().map(str::to_string) else {
            self.set_status(StatusMessage::warning("No active connection"));
            return;
        };
        let Some(active) = self.tabs.get(&active_id) else {
            return;
        };
        if !active.is_connected() {
            self.set_status(StatusMessage::warning("Not connected"));
            return;
        }
        let config = active.config().clone();
        let tab_id = format!("sftp-{}", Uuid::new_v4());
        self.set_status(StatusMessage::info(format!(
            "Opening SFTP to {}...",
            config.host
        )));
        self.effects.push(AppEffect::OpenSftp {
            tab_id,
            origin_tab_id: active_id,
            config,
        });
    }

    fn cycle_tab(&mut self, forward: bool) {
        let ids = self.tabs.ids();
        let current = self.tabs.active_id();
        let next = if forward {
            crate::app::tab_navigation::next_tab_id(&ids, current)
        } else {
            crate::app::tab_navigation::previous_tab_id(&ids, current)
        };
        if let Some(id) = next {
            self.activate_tab(&id);
        }
    }

    fn goto_tab_from_key(&mut self, key_name: &str) {
        let Some(num) = key_name
            .strip_prefix('f')
            .and_then(|n| n.parse::<usize>().ok())
        else {
            return;
        };
        if !(2..=12).contains(&num) {
            return;
        }
        let ids = self.tabs.ids();
        if let Some(id) = crate::app::tab_navigation::tab_id_at(&ids, num - 2) {
            self.activate_tab(&id);
        }
    }

    fn activate_tab(&mut self, id: &str) {
        if self.tabs.get(id).is_none() {
            return;
        }
        // A hidden tab must not keep a stale selection that could later leak
        // into copied text; clear it when it goes to the background.
        if let Some(previous) = self.tabs.active_id().map(str::to_string) {
            if previous != id {
                if let Some(tab) = self.tabs.get_mut(&previous).and_then(Tab::as_terminal_mut) {
                    tab.selection = None;
                }
            }
        }
        self.tabs.set_active(id);
        self.focus_content();
        self.terminal_drag = None;
        if self
            .tabs
            .get(id)
            .is_some_and(|tab| matches!(tab, Tab::Sftp(_)))
        {
            self.refresh_sftp_if_due(id, false, Instant::now());
        }
    }

    fn refresh_sftp_if_due(&mut self, tab_id: &str, force: bool, now: Instant) {
        let requests = self
            .tabs
            .get_mut(tab_id)
            .and_then(|tab| tab.as_sftp_mut())
            .and_then(|tab| tab.state.begin_refresh(force, now));
        if let Some((local, remote)) = requests {
            self.effects.push(AppEffect::LoadLocal {
                tab_id: tab_id.to_string(),
                request: local,
            });
            let client = self
                .tabs
                .get(tab_id)
                .and_then(Tab::as_sftp)
                .map(|tab| tab.client.clone());
            if let Some(client) = client {
                self.effects.push(AppEffect::LoadRemote {
                    tab_id: tab_id.to_string(),
                    request: remote,
                    client,
                });
            }
        }
    }

    pub fn close_tab(&mut self, id: &str) {
        let Some(removed) = self.tabs.remove(id) else {
            return;
        };
        match removed.tab {
            Tab::Terminal(mut tab) => {
                if let Some(ssh) = tab.ssh.take() {
                    self.effects.push(AppEffect::Disconnect(ssh));
                }
            }
            Tab::Sftp(mut tab) => {
                tab.state.destroy();
                self.effects.push(AppEffect::CloseSftp(tab.client.clone()));
            }
        }
        self.refresh_live_connections();
        if self.tabs.is_empty() {
            self.focus = FocusZone::Sidebar;
            self.terminal_drag = None;
        } else if removed.was_active {
            self.focus_content();
            self.terminal_drag = None;
            if let Some(new_id) = removed.new_active {
                self.refresh_sftp_if_due(&new_id, false, Instant::now());
            }
        }
    }

    fn request_local_load(&mut self, tab_id: &str, path_override: Option<&str>) {
        let request = self
            .tabs
            .get_mut(tab_id)
            .and_then(|tab| tab.as_sftp_mut())
            .map(|tab| tab.state.begin_load_local(path_override));
        if let Some(request) = request {
            self.effects.push(AppEffect::LoadLocal {
                tab_id: tab_id.to_string(),
                request,
            });
        }
    }

    fn request_remote_load(&mut self, tab_id: &str, path_override: Option<&str>) {
        let outcome = self
            .tabs
            .get_mut(tab_id)
            .and_then(|tab| tab.as_sftp_mut())
            .map(|tab| {
                (
                    tab.state.begin_load_remote(path_override),
                    tab.client.clone(),
                )
            });
        if let Some((request, client)) = outcome {
            self.effects.push(AppEffect::LoadRemote {
                tab_id: tab_id.to_string(),
                request,
                client,
            });
        }
    }

    fn copy_sftp_status(&mut self, tab_id: &str) {
        if self.tabs.active_id() != Some(tab_id) {
            return;
        }
        let status = self
            .tabs
            .get_mut(tab_id)
            .and_then(|tab| tab.as_sftp_mut())
            .and_then(|tab| tab.state.take_status());
        if let Some(status) = status {
            self.set_status(status);
        }
    }

    // ------------------------------------------------------------------
    // Terminal actions
    // ------------------------------------------------------------------

    fn send_key_to_terminal(&mut self, key: &NormalizedKey) {
        let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) else {
            return;
        };
        if tab.state != SshConnectionState::Connected {
            return;
        }
        let bytes = encode_key(key, tab.term.application_cursor());
        if bytes.is_empty() {
            return;
        }
        if let Some(ssh) = &tab.ssh {
            ssh.send_input(bytes);
        }
    }

    fn handle_terminal_page(&mut self, up: bool, key: &NormalizedKey) {
        let step = scroll_step(self.last_terminal_area.height.max(1));
        let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) else {
            return;
        };
        let route = page_key_route(tab.alt_screen.active(), key.shift);
        match route {
            PageRoute::ForwardRemote => {
                tab.term.scroll_to_bottom();
                if tab.state == SshConnectionState::Connected {
                    let mut forward = key.clone();
                    forward.ctrl = false;
                    forward.meta = false;
                    forward.shift = key.shift;
                    let bytes = encode_key(&forward, tab.term.application_cursor());
                    if let Some(ssh) = &tab.ssh {
                        ssh.send_input(bytes);
                    }
                }
            }
            PageRoute::ScrollLocal => {
                if up {
                    tab.term.scroll_up(step);
                } else {
                    tab.term.scroll_down(step);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Form actions
    // ------------------------------------------------------------------

    fn open_form(&mut self, existing: Option<ConnectionConfig>) {
        if self.form.is_some() {
            return;
        }
        let hydrated = match (&existing, &self.store) {
            (Some(connection), Some(store)) => store
                .with_credentials(connection, false)
                .unwrap_or_else(|_| connection.clone()),
            _ => existing.clone().unwrap_or_else(|| {
                ConnectionConfig::new("", "", "", 22, "", crate::types::AuthType::Key)
            }),
        };
        if existing.is_some() {
            self.form = Some(FormModal::new(Some(hydrated)));
        } else {
            // New form must not inherit placeholder values.
            let _ = hydrated;
            self.form = Some(FormModal::new(None));
        }
        self.form_mouse_drag = None;
        self.last_click = None;
    }

    fn close_form(&mut self) {
        self.form = None;
        self.form_eye_held = false;
        self.form_mouse_drag = None;
        self.last_click = None;
        if self.confirm.is_none() {
            self.focus = FocusZone::Sidebar;
        }
    }

    fn handle_form_binding(&mut self, id: ActionId) {
        match id {
            ActionId::FormCancel => {
                if self.form.is_some() {
                    self.close_form();
                }
            }
            ActionId::FormSubmit => {
                let Some(form) = self.form.as_mut() else {
                    return;
                };
                match form.focus {
                    FormFocus::Cancel => {
                        self.close_form();
                    }
                    FormFocus::Delete => self.request_form_delete(),
                    _ => self.submit_form(),
                }
            }
            ActionId::FormDelete => self.request_form_delete(),
            ActionId::FormNextField | ActionId::FormFocusNext => {
                if let Some(form) = self.form.as_mut() {
                    form.move_focus(true);
                }
            }
            ActionId::FormPrevField | ActionId::FormFocusPrev => {
                if let Some(form) = self.form.as_mut() {
                    form.move_focus(false);
                }
            }
            ActionId::FormAuthKey => {
                if let Some(form) = self.form.as_mut() {
                    form.set_auth_type(crate::types::AuthType::Key);
                }
            }
            ActionId::FormAuthPassword => {
                if let Some(form) = self.form.as_mut() {
                    form.set_auth_type(crate::types::AuthType::Password);
                }
            }
            _ => {}
        }
    }

    fn request_form_delete(&mut self) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        let Some(existing) = form.existing.clone() else {
            return;
        };
        if form.deleting || form.submitting {
            return;
        }
        form.sync_state();
        form.deleting = true;
        let name = if form.state.name.trim().is_empty() {
            existing.name.clone()
        } else {
            form.state.name.trim().to_string()
        };
        let request = ConfirmRequest::new(
            "Delete connection",
            format!("Delete \"{name}\"? This cannot be undone."),
        )
        .confirm_label("Delete")
        .danger(true);
        self.open_confirm(
            request,
            ConfirmAction::DeleteFromForm {
                id: existing.id,
                name,
            },
        );
    }

    fn submit_form(&mut self) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if form.submitting || form.deleting {
            return;
        }
        let existing_id = form.existing.as_ref().map(|c| c.id.clone());
        let config = match form.try_build() {
            Ok(config) => config,
            Err(_) => return,
        };
        if let Some(store) = self.store.clone() {
            let result = if let Some(id) = &existing_id {
                let update = ConnectionUpdate {
                    name: Some(config.name.clone()),
                    host: Some(config.host.clone()),
                    port: Some(config.port),
                    username: Some(config.username.clone()),
                    auth_type: Some(config.auth_type),
                    private_key_path: Some(config.private_key_path.clone()),
                    passphrase: Some(config.passphrase.clone()),
                    password: Some(config.password.clone()),
                    created_at: None,
                    last_connected_at: Some(config.last_connected_at.clone()),
                };
                store.update(id, update)
            } else {
                store.add(config.clone())
            };
            if let Err(err) = result {
                let message = format!("Save failed: {err}");
                if let Some(form) = self.form.as_mut() {
                    form.show_error(message.clone());
                }
                self.set_status(StatusMessage::error(message));
                return;
            }
            let saved_id = existing_id.clone().unwrap_or_else(|| config.id.clone());
            if let Err(err) = self.reload_connections(Some(&saved_id)) {
                self.set_status(StatusMessage::error(format!("Save failed: {err}")));
                return;
            }
        } else if let Some(id) = &existing_id {
            if let Some(slot) = self.connections.iter_mut().find(|c| &c.id == id) {
                let mut updated = config.clone();
                updated.id = id.clone();
                *slot = updated;
            } else {
                self.connections.push(config.clone());
            }
            self.selected_connection = self
                .connections
                .iter()
                .position(|c| c.id == existing_id.clone().unwrap_or_default())
                .unwrap_or(self.selected_connection);
        } else {
            self.connections.push(config.clone());
            self.selected_connection = self.connections.len().saturating_sub(1);
        }
        self.ensure_sidebar_selection_visible();
        let name = config.name.clone();
        self.form = None;
        self.form_eye_held = false;
        self.form_mouse_drag = None;
        self.focus = FocusZone::Sidebar;
        self.set_status(StatusMessage::success(format!("Saved: {name}")));
    }

    // ------------------------------------------------------------------
    // SFTP actions
    // ------------------------------------------------------------------

    fn handle_sftp_binding(&mut self, id: ActionId) {
        let Some(tab_id) = self.tabs.active_id().map(str::to_string) else {
            return;
        };
        if !self
            .tabs
            .get(&tab_id)
            .is_some_and(|tab| matches!(tab, Tab::Sftp(_)))
        {
            return;
        }

        match id {
            ActionId::SftpCancelTransfer => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cancel_transfer();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpCmdExecute => {
                let command = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(|tab| tab.as_sftp_mut())
                    .and_then(|tab| tab.state.take_command_to_execute());
                if let Some(command) = command {
                    self.execute_sftp_command(&tab_id, &command);
                }
            }
            ActionId::SftpCmdCancel => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.exit_command_mode();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpCmdHistoryPrev => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_history_prev();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpCmdHistoryNext => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_history_next();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpCmdBackspace => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_backspace();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpCmdLeft => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_left();
                }
            }
            ActionId::SftpCmdRight => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_right();
                }
            }
            ActionId::SftpCmdHome => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_home();
                }
            }
            ActionId::SftpCmdEnd => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.cmd_end();
                }
            }
            ActionId::SftpCmdComplete => self.start_sftp_completion(&tab_id),
            ActionId::SftpPageUp
            | ActionId::SftpPageDown
            | ActionId::SftpUp
            | ActionId::SftpDown => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    let step = tab.state.active_panel().page_step();
                    let delta = match id {
                        ActionId::SftpPageUp => -step,
                        ActionId::SftpPageDown => step,
                        ActionId::SftpUp => -1,
                        _ => 1,
                    };
                    tab.state.move_selection(delta);
                }
            }
            ActionId::SftpSwitchPanel => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.switch_panel();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpEnter => {
                let moved = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(Tab::as_sftp_mut)
                    .and_then(|tab| tab.state.enter_selected());
                if let Some((side, path)) = moved {
                    self.copy_sftp_status(&tab_id);
                    match side {
                        PanelSide::Local => self.request_local_load(&tab_id, Some(&path)),
                        PanelSide::Remote => self.request_remote_load(&tab_id, Some(&path)),
                    }
                }
            }
            ActionId::SftpParent => {
                let moved = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(Tab::as_sftp_mut)
                    .and_then(|tab| tab.state.go_parent());
                if let Some((side, path)) = moved {
                    self.copy_sftp_status(&tab_id);
                    match side {
                        PanelSide::Local => self.request_local_load(&tab_id, Some(&path)),
                        PanelSide::Remote => self.request_remote_load(&tab_id, Some(&path)),
                    }
                }
            }
            ActionId::SftpCommandMode => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.enter_command_mode(None);
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpPrefillUpload => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.prefill_upload();
                }
                self.copy_sftp_status(&tab_id);
            }
            ActionId::SftpPrefillDownload => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    tab.state.prefill_download();
                }
                self.copy_sftp_status(&tab_id);
            }
            _ => {}
        }
    }

    fn handle_sftp_unmatched_key(&mut self, key: &NormalizedKey) {
        if key.ctrl || key.meta {
            return;
        }
        let Some(tab_id) = self.tabs.active_id().map(str::to_string) else {
            return;
        };
        let text = if key.printable && !key.sequence.is_empty() {
            key.sequence.clone()
        } else if key.name == "space" && !key.ctrl && !key.meta {
            " ".to_string()
        } else {
            return;
        };
        let inserted = if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
            if tab.state.cmd_mode {
                tab.state.cmd_insert_text(&text);
                true
            } else {
                false
            }
        } else {
            false
        };
        if inserted {
            self.copy_sftp_status(&tab_id);
        }
    }

    fn start_sftp_completion(&mut self, tab_id: &str) {
        let local_home = self.home_dir.to_string_lossy().to_string();
        let outcome = self
            .tabs
            .get_mut(tab_id)
            .and_then(Tab::as_sftp_mut)
            .map(|tab| (tab.state.start_completion(), tab.client.clone()));
        let Some((completion, client)) = outcome else {
            return;
        };
        match completion {
            crate::sftp::tab::CompletionStart::Handled => self.copy_sftp_status(tab_id),
            crate::sftp::tab::CompletionStart::Path(request) => {
                self.effects.push(AppEffect::CompletePath {
                    tab_id: tab_id.to_string(),
                    request,
                    local_home,
                    client,
                });
            }
        }
    }

    fn execute_sftp_command(&mut self, tab_id: &str, input: &str) {
        let local_home = self.home_dir.to_string_lossy().to_string();
        let mut immediate_status: Option<StatusMessage> = None;
        let mut effect: Option<AppEffect> = None;

        {
            let Some(tab) = self.tabs.get_mut(tab_id).and_then(Tab::as_sftp_mut) else {
                return;
            };
            let plan = plan_command(&tab.state, input, &local_home);
            match plan {
                SftpPlan::Status { status } => {
                    tab.state.set_status(status);
                    immediate_status = tab.state.take_status();
                }
                SftpPlan::Upload {
                    ref local_path,
                    ref remote_path,
                    ref file_name,
                    ..
                } => {
                    if let Some((_id, cancel)) = tab
                        .state
                        .begin_transfer(TransferDirection::Upload, file_name)
                    {
                        tab.state.set_status(StatusMessage::new(
                            format!("Uploading {local_path} → {remote_path}... (Esc to cancel)"),
                            StatusKind::Warning,
                        ));
                        immediate_status = tab.state.take_status();
                        let context = exec_context_for_state(&tab.state, &local_home, cancel);
                        effect = Some(AppEffect::ExecuteSftpPlan {
                            tab_id: tab_id.to_string(),
                            plan,
                            context,
                            client: tab.client.clone(),
                        });
                    } else {
                        immediate_status = tab.state.take_status();
                    }
                }
                SftpPlan::Download {
                    ref remote_path,
                    ref local_path,
                    ref file_name,
                    ..
                } => {
                    if let Some((_id, cancel)) = tab
                        .state
                        .begin_transfer(TransferDirection::Download, file_name)
                    {
                        tab.state.set_status(StatusMessage::new(
                            format!("Downloading {remote_path} → {local_path}... (Esc to cancel)"),
                            StatusKind::Warning,
                        ));
                        immediate_status = tab.state.take_status();
                        let context = exec_context_for_state(&tab.state, &local_home, cancel);
                        effect = Some(AppEffect::ExecuteSftpPlan {
                            tab_id: tab_id.to_string(),
                            plan,
                            context,
                            client: tab.client.clone(),
                        });
                    } else {
                        immediate_status = tab.state.take_status();
                    }
                }
                other => {
                    if let SftpPlan::Hidden { show } = &other {
                        tab.state.show_system_files = *show;
                    }
                    let initial = match &other {
                        SftpPlan::ChangeDir { target, .. } => Some(StatusMessage::new(
                            format!("Changing directory: {target}..."),
                            StatusKind::Warning,
                        )),
                        SftpPlan::Refresh => Some(StatusMessage::info("Refreshing...")),
                        _ => None,
                    };
                    if let Some(status) = initial {
                        tab.state.set_status(status);
                        immediate_status = tab.state.take_status();
                    }
                    let cancel = tokio_util::sync::CancellationToken::new();
                    let context = exec_context_for_state(&tab.state, &local_home, cancel);
                    effect = Some(AppEffect::ExecuteSftpPlan {
                        tab_id: tab_id.to_string(),
                        plan: other,
                        context,
                        client: tab.client.clone(),
                    });
                }
            }
        }

        if let Some(status) = immediate_status {
            self.set_status(status);
        }
        if let Some(effect) = effect {
            self.effects.push(effect);
        }
    }

    // ------------------------------------------------------------------
    // Background events
    // ------------------------------------------------------------------

    pub fn handle_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Tick => {
                self.tick(Instant::now());
            }
            AppEvent::Terminal(event) => self.handle_terminal_event(event),
            AppEvent::Ssh { tab_id, event } => self.handle_ssh_event(&tab_id, event),
            AppEvent::SshHandleReady { tab_id, handle } => {
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_terminal_mut) {
                    tab.ssh = Some(handle);
                } else {
                    handle.close();
                }
            }
            AppEvent::SftpConnectFinished {
                tab_id,
                origin_tab_id,
                config,
                local_path,
                result,
            } => {
                self.handle_sftp_connect_finished(tab_id, origin_tab_id, config, local_path, result)
            }
            AppEvent::SftpLocalLoaded {
                tab_id,
                token,
                path,
                result,
            } => {
                let applied = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(Tab::as_sftp_mut)
                    .is_some_and(|tab| tab.state.apply_local_load(token, &path, result));
                if applied {
                    self.copy_sftp_status(&tab_id);
                }
            }
            AppEvent::SftpRemoteLoaded {
                tab_id,
                token,
                path,
                result,
            } => {
                let applied = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(Tab::as_sftp_mut)
                    .is_some_and(|tab| tab.state.apply_remote_load(token, &path, result));
                if applied {
                    self.copy_sftp_status(&tab_id);
                }
            }
            AppEvent::SftpCompletionFinished {
                tab_id,
                request_id,
                result,
            } => {
                let applied = self
                    .tabs
                    .get_mut(&tab_id)
                    .and_then(Tab::as_sftp_mut)
                    .is_some_and(|tab| tab.state.apply_completion(request_id, result));
                if applied {
                    self.copy_sftp_status(&tab_id);
                }
            }
            AppEvent::SftpCommandProgress {
                tab_id,
                transfer_id,
                transferred,
                total,
            } => {
                let now = Instant::now();
                let mut status_text: Option<(String, StatusKind)> = None;
                if let Some(tab) = self.tabs.get_mut(&tab_id).and_then(Tab::as_sftp_mut) {
                    if tab
                        .state
                        .update_transfer_progress(transfer_id, transferred, total)
                    {
                        if let Some(transfer) = &tab.state.transfer {
                            let speed = match self.progress_sample {
                                Some((last_at, last_bytes))
                                    if now.saturating_duration_since(last_at)
                                        >= Duration::from_millis(50) =>
                                {
                                    let elapsed =
                                        now.saturating_duration_since(last_at).as_secs_f64();
                                    let bytes = transferred.saturating_sub(last_bytes) as f64;
                                    if elapsed > 0.0 {
                                        Some((bytes / elapsed) as u64)
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if speed.is_some()
                                || self.progress_sample.is_none()
                                || now.saturating_duration_since(self.progress_sample.unwrap().0)
                                    >= Duration::from_millis(100)
                            {
                                self.progress_sample = Some((now, transferred));
                            }
                            let mut text =
                                format_transfer_progress(&transfer.label, transferred, total);
                            if let Some(speed) = speed.filter(|s| *s > 0) {
                                text.push_str(&format!(" {}/s", format_size(speed)));
                            }
                            status_text = Some((text, StatusKind::Warning));
                        }
                    }
                }
                if let Some((text, kind)) = status_text {
                    self.set_status(StatusMessage::new(text, kind));
                }
            }
            AppEvent::SftpCommandFinished { tab_id, outcome } => {
                self.handle_sftp_command_finished(&tab_id, outcome);
            }
            AppEvent::ConfirmRequested { request, responder } => {
                self.open_confirm(request, ConfirmAction::Responder(responder));
            }
        }
    }

    fn handle_sftp_connect_finished(
        &mut self,
        tab_id: String,
        origin_tab_id: String,
        config: ConnectionConfig,
        local_path: String,
        result: Result<SftpReady, String>,
    ) {
        match result {
            Err(message) => {
                self.set_status(StatusMessage::error(format!("SFTP error: {message}")));
            }
            Ok(ready) => {
                if self.tabs.get(&origin_tab_id).is_none() {
                    self.effects.push(AppEffect::CloseSftp(ready.client));
                    self.set_status(StatusMessage::warning("SFTP cancelled: connection closed"));
                    return;
                }
                let mut state = SftpState::new(local_path, ready.remote_home.clone())
                    .with_remote_home(ready.remote_home);
                state.active_side = PanelSide::Remote;
                let tab = SftpTab::new(tab_id.clone(), config.clone(), ready.client, state);
                self.tabs.add(Tab::Sftp(tab));
                self.tabs.set_active(&tab_id);
                self.focus = FocusZone::Sftp;
                self.refresh_live_connections();
                self.set_status(StatusMessage::success(format!(
                    "SFTP connected to {}",
                    config.host
                )));
                self.request_local_load(&tab_id, None);
                self.request_remote_load(&tab_id, None);
            }
        }
    }

    fn handle_sftp_command_finished(&mut self, tab_id: &str, outcome: CommandOutcome) {
        let mut status = None;
        let reloads: Vec<ReloadTarget> = outcome.reloads.clone();
        if let Some(tab) = self.tabs.get_mut(tab_id).and_then(Tab::as_sftp_mut) {
            tab.state.apply_command_outcome(&outcome);
            status = tab.state.take_status();
        }
        if let Some(status) = status {
            self.set_status(status);
        }
        if self.tabs.get(tab_id).is_none() {
            return;
        }
        for target in reloads {
            match target.side {
                PanelSide::Local => self.request_local_load(tab_id, target.path.as_deref()),
                PanelSide::Remote => self.request_remote_load(tab_id, target.path.as_deref()),
            }
        }
    }

    fn handle_ssh_event(&mut self, tab_id: &str, event: SshEvent) {
        let host = match self.tabs.get(tab_id) {
            Some(Tab::Terminal(tab)) => tab.config.host.clone(),
            _ => return,
        };
        match event {
            SshEvent::Connected => {
                let mut connection_id = None;
                if let Some(tab) = self.tabs.get_mut(tab_id).and_then(Tab::as_terminal_mut) {
                    tab.state = SshConnectionState::Connected;
                    tab.last_error = None;
                    connection_id = Some(tab.config.id.clone());
                }
                self.refresh_live_connections();
                self.set_status(StatusMessage::success(format!("Connected to {host}")));
                if let Some(id) = connection_id {
                    self.mark_connected(&id);
                }
            }
            SshEvent::ShellReady => {}
            SshEvent::Data(data) => {
                if let Some(tab) = self.tabs.get_mut(tab_id).and_then(Tab::as_terminal_mut) {
                    tab.alt_screen.feed(&data);
                    tab.term.feed(&data);
                }
            }
            SshEvent::Error { kind: _, message } => {
                if let Some(tab) = self.tabs.get_mut(tab_id).and_then(Tab::as_terminal_mut) {
                    tab.state = SshConnectionState::Disconnected;
                    tab.last_error = Some(message.clone());
                }
                let was_active = self.tabs.active_id() == Some(tab_id);
                self.close_tab(tab_id);
                if self.tabs.is_empty() && was_active {
                    self.idle_error = Some(message.clone());
                }
                self.set_status(StatusMessage::error(format!(
                    "Connection failed ({host}): {message}"
                )));
            }
            SshEvent::ShellClosed | SshEvent::Closed => {
                self.close_tab(tab_id);
                self.set_status(StatusMessage::warning(format!(
                    "Connection closed ({host})"
                )));
            }
        }
    }

    fn mark_connected(&mut self, connection_id: &str) {
        let timestamp = now_iso();
        if let Some(conn) = self.connections.iter_mut().find(|c| c.id == connection_id) {
            conn.last_connected_at = Some(timestamp.clone());
        }
        for tab in self.tabs.tabs_mut() {
            let config = match tab {
                Tab::Terminal(t) => &mut t.config,
                Tab::Sftp(t) => &mut t.config,
            };
            if config.id == connection_id {
                config.last_connected_at = Some(timestamp.clone());
            }
        }
        if let Some(store) = &self.store {
            if let Err(err) = store.update(
                connection_id,
                ConnectionUpdate::with_last_connected_at(timestamp),
            ) {
                log_warn(
                    "app",
                    &format!("Failed to persist lastConnectedAt for {connection_id}: {err}"),
                );
            }
        }
    }

    // ------------------------------------------------------------------
    // Paste handling (bracketed paste / right-click)
    // ------------------------------------------------------------------

    pub fn handle_paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.help.is_some() {
            return;
        }
        if self.confirm.is_some() {
            return;
        }
        if self.form.is_some() {
            if let Some(form) = self.form.as_mut() {
                form.paste_text(text);
            }
            self.set_status(StatusMessage::success("Pasted to form"));
            return;
        }
        match self.focus {
            FocusZone::Terminal => {
                self.paste_to_active_terminal(text);
            }
            FocusZone::Sftp => {
                let pasted = self
                    .tabs
                    .active_mut()
                    .and_then(Tab::as_sftp_mut)
                    .is_some_and(|tab| {
                        if tab.state.cmd_mode {
                            tab.state.cmd_insert_text(text);
                            true
                        } else {
                            false
                        }
                    });
                if pasted {
                    if let Some(id) = self.tabs.active_id().map(str::to_string) {
                        self.copy_sftp_status(&id);
                    }
                    self.set_status(StatusMessage::success("Pasted to SFTP"));
                } else {
                    self.set_status(StatusMessage::warning("Nothing to paste to"));
                }
            }
            FocusZone::Sidebar => {
                self.set_status(StatusMessage::warning("Nothing to paste to"));
            }
        }
    }

    fn paste_to_active_terminal(&mut self, text: &str) {
        let normalized = clipboard::normalize_paste_str(text);
        if normalized.is_empty() {
            self.set_status(StatusMessage::warning("Clipboard is empty"));
            return;
        }
        let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) else {
            self.set_status(StatusMessage::warning("Nothing to paste to"));
            return;
        };
        if tab.state != SshConnectionState::Connected || tab.ssh.is_none() {
            self.set_status(StatusMessage::warning("Not connected"));
            return;
        }
        let encoded = encode_paste(&normalized, tab.term.bracketed_paste());
        if let Some(ssh) = &tab.ssh {
            ssh.send_input(encoded);
        }
        self.set_status(StatusMessage::success("Pasted to terminal"));
    }

    fn paste_from_clipboard(&mut self) {
        let (text, status) = handle_read_outcome(self.clipboard.read());
        if let Some(status) = status {
            self.set_status(status);
            return;
        }
        if let Some(text) = text {
            self.handle_paste(&text);
        }
    }

    // ------------------------------------------------------------------
    // Mouse handling
    // ------------------------------------------------------------------

    fn is_double_click(&mut self, target: ClickTarget, now: Instant) -> bool {
        let is_double = matches!(
            &self.last_click,
            Some((last_target, last_at))
                if *last_target == target
                    && now.saturating_duration_since(*last_at)
                        <= Duration::from_millis(DOUBLE_CLICK_MS)
        );
        self.last_click = if is_double { None } else { Some((target, now)) };
        is_double
    }

    fn handle_terminal_event(&mut self, event: crossterm::event::Event) {
        use crossterm::event::Event;
        match event {
            Event::Key(key) => self.handle_key_event(&key),
            Event::Mouse(mouse) => {
                log_debug(
                    "input",
                    &format!(
                        "mouse {:?} at ({}, {})",
                        mouse.kind, mouse.column, mouse.row
                    ),
                );
                self.handle_mouse(mouse);
            }
            Event::Paste(text) => {
                log_debug(
                    "input",
                    &format!("bracketed paste ({} chars)", text.chars().count()),
                );
                self.handle_paste(&text);
            }
            Event::Resize(cols, rows) => {
                log_debug("input", &format!("resize {cols}x{rows}"));
                self.on_resize(cols, rows);
            }
            Event::FocusGained | Event::FocusLost => {}
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) {
        let col = event.column;
        let row = event.row;
        let screen = Rect::new(0, 0, self.viewport.0, self.viewport.1);
        let now = Instant::now();

        // Help popup is topmost.
        if self.help.is_some() {
            match event.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if self.help_rect.contains((col, row).into()) {
                        self.help_drag = Some((col, row));
                    }
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    if let (Some((last_x, last_y)), Some(help)) =
                        (self.help_drag, self.help.as_mut())
                    {
                        let dx = i32::from(col) - i32::from(last_x);
                        let dy = i32::from(row) - i32::from(last_y);
                        let current = crate::ui::help_popup::help_popup_rect(screen, help.position);
                        help.drag_to(screen, current, dx, dy);
                        self.help_drag = Some((col, row));
                    }
                }
                MouseEventKind::Up(_) => {
                    self.help_drag = None;
                }
                MouseEventKind::ScrollUp => {
                    if let Some(help) = self.help.as_mut() {
                        help.scroll_up(3);
                    }
                }
                MouseEventKind::ScrollDown => {
                    if let Some(help) = self.help.as_mut() {
                        help.scroll_down(3);
                    }
                }
                _ => {}
            }
            return;
        }

        // Confirm dialog is modal.
        if self.confirm.is_some() {
            if let MouseEventKind::Down(MouseButton::Left) = event.kind {
                let pos: ratatui::layout::Position = (col, row).into();
                if self.confirm_hits.cancel_button.contains(pos) {
                    self.resolve_confirm(false);
                } else if self.confirm_hits.confirm_button.contains(pos) {
                    self.resolve_confirm(true);
                }
            }
            return;
        }

        // Form modal.
        if self.form.is_some() {
            self.handle_form_mouse(event);
            return;
        }
        let _ = screen;

        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(event.kind, MouseEventKind::ScrollUp);
                let pos: ratatui::layout::Position = (col, row).into();
                if self.last_terminal_area.contains(pos) {
                    if let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) {
                        if up {
                            tab.term.scroll_up(3);
                        } else {
                            tab.term.scroll_down(3);
                        }
                    }
                } else if self.sidebar_rect.contains(pos) {
                    let delta = if up { -1 } else { 1 };
                    crate::ui::sidebar::scroll_by(
                        self.sidebar_rect,
                        self.connections.len(),
                        delta,
                        &mut self.sidebar_scroll,
                    );
                } else if self.sftp_local_area.contains(pos) || self.sftp_remote_area.contains(pos)
                {
                    let side = if self.sftp_local_area.contains(pos) {
                        PanelSide::Local
                    } else {
                        PanelSide::Remote
                    };
                    let delta = if up { -3 } else { 3 };
                    if let Some(tab) = self.tabs.active_mut().and_then(Tab::as_sftp_mut) {
                        tab.state.panel_mut(side).scroll_by(delta);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => self.handle_left_down(col, row, now),
            MouseEventKind::Drag(MouseButton::Left) => self.handle_left_drag(col, row),
            MouseEventKind::Up(MouseButton::Left) => self.handle_left_up(),
            MouseEventKind::Down(MouseButton::Right) => self.handle_right_down(col, row),
            _ => {}
        }
    }

    fn handle_form_mouse(&mut self, event: MouseEvent) {
        let col = event.column;
        let row = event.row;
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let pos: ratatui::layout::Position = (col, row).into();
                self.form_mouse_drag = None;
                if !self.form_hits.popup.contains(pos) {
                    return;
                }
                if self.form_hits.eye.is_some_and(|eye| eye.contains(pos)) {
                    self.form_eye_held = true;
                    if let Some(form) = self.form.as_mut() {
                        form.set_reveal_password(true);
                    }
                    return;
                }
                if self.form_hits.save.contains(pos) {
                    self.submit_form();
                    return;
                }
                if self.form_hits.cancel.contains(pos) {
                    self.close_form();
                    return;
                }
                if self
                    .form_hits
                    .delete
                    .is_some_and(|button| button.contains(pos))
                {
                    self.request_form_delete();
                    return;
                }
                let field_hit = self
                    .form_hits
                    .fields
                    .iter()
                    .find(|(_, rect)| rect.contains(pos))
                    .map(|(field, rect)| (*field, *rect));
                if let Some((field, rect)) = field_hit {
                    if field == FormFocus::Auth {
                        if let Some(form) = self.form.as_mut() {
                            form.toggle_auth_type();
                        }
                        return;
                    }
                    let offset = self
                        .form
                        .as_ref()
                        .and_then(|form| form.text_offset_at_column(field, rect, col));
                    if let Some(offset) = offset {
                        if let Some(form) = self.form.as_mut() {
                            form.focus_field_mouse(field, Some(offset));
                        }
                        self.form_mouse_drag = Some((field, offset));
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((field, anchor)) = self.form_mouse_drag else {
                    return;
                };
                let Some(rect) = self
                    .form_hits
                    .fields
                    .iter()
                    .find(|(hit, _)| *hit == field)
                    .map(|(_, rect)| *rect)
                else {
                    return;
                };
                let offset = self
                    .form
                    .as_ref()
                    .and_then(|form| form.text_offset_at_column(field, rect, col));
                if let Some(offset) = offset {
                    if let Some(form) = self.form.as_mut() {
                        form.select_text_mouse(field, anchor, offset);
                    }
                }
            }
            MouseEventKind::Up(_) => {
                if let Some((field, _)) = self.form_mouse_drag.take() {
                    if let Some(form) = self.form.as_mut() {
                        form.finish_mouse_selection(field);
                    }
                }
                if self.form_eye_held {
                    self.form_eye_held = false;
                    if let Some(form) = self.form.as_mut() {
                        form.set_reveal_password(false);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let pos: ratatui::layout::Position = (col, row).into();
                if !self.form_hits.popup.contains(pos) {
                    return;
                }
                let field_hit = self
                    .form_hits
                    .fields
                    .iter()
                    .find(|(field, rect)| field.is_editable_input() && rect.contains(pos))
                    .map(|(field, rect)| (*field, *rect));
                let Some((field, rect)) = field_hit else {
                    return;
                };
                let offset = self
                    .form
                    .as_ref()
                    .and_then(|form| form.text_offset_at_column(field, rect, col));
                if let Some(form) = self.form.as_mut() {
                    form.focus_field_mouse(field, offset);
                }
                let (text, status) = handle_read_outcome(self.clipboard.read());
                if let Some(status) = status {
                    self.set_status(status);
                } else if let Some(text) = text {
                    if let Some(form) = self.form.as_mut() {
                        form.paste_text(&text);
                    }
                    self.set_status(StatusMessage::success("Pasted to form"));
                }
            }
            _ => {}
        }
    }

    fn handle_left_down(&mut self, col: u16, row: u16, now: Instant) {
        let pos: ratatui::layout::Position = (col, row).into();
        // Toolbar.
        if let Some(hit) = self
            .toolbar_hits
            .iter()
            .find(|hit| hit.rect.contains(pos))
            .copied()
        {
            self.last_click = None;
            self.handle_toolbar_action(hit.action);
            return;
        }
        // Divider.
        if self.divider_rect.contains(pos) {
            self.last_click = None;
            self.divider_drag = Some((col, self.sidebar_width));
            return;
        }
        // Sidebar.
        if self.sidebar_rect.contains(pos) {
            let inner = Rect::new(
                self.sidebar_rect.x + 1,
                self.sidebar_rect.y + 1,
                self.sidebar_rect.width.saturating_sub(2),
                self.sidebar_rect.height.saturating_sub(2),
            );
            let mut hit_item = false;
            if inner.contains(pos) && !self.connections.is_empty() {
                let item_row = usize::from(row.saturating_sub(inner.y));
                let index = self.sidebar_scroll + item_row / 2;
                if index < self.connections.len() {
                    hit_item = true;
                    self.selected_connection = index;
                    self.focus = FocusZone::Sidebar;
                    self.ensure_sidebar_selection_visible();
                    if self.is_double_click(ClickTarget::SidebarItem(index), now) {
                        self.connect_selected();
                    }
                }
            }
            if !hit_item {
                self.last_click = None;
            }
            return;
        }
        // Tab bar.
        if let Some((tab_id, _)) = self
            .tab_hits
            .iter()
            .find(|(_, rect)| rect.contains(pos))
            .cloned()
        {
            if self.is_double_click(ClickTarget::Tab(tab_id.clone()), now) {
                self.close_tab(&tab_id);
            } else {
                self.activate_tab(&tab_id);
            }
            return;
        }
        // Terminal panel.
        if self.last_terminal_area.contains(pos) {
            let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) else {
                return;
            };
            self.last_click = None;
            self.focus = FocusZone::Terminal;
            if tab.state != SshConnectionState::Connected {
                return;
            }
            let col = (col.saturating_sub(self.last_terminal_area.x))
                .min(tab.term.cols().saturating_sub(1));
            let row = (row.saturating_sub(self.last_terminal_area.y))
                .min(tab.term.rows().saturating_sub(1));
            let point = (row, col);
            tab.selection = Some((point, point));
            self.terminal_drag = Some(((point, point), (point, point)));
            return;
        }
        // SFTP panels.
        for (side, area) in [
            (PanelSide::Local, self.sftp_local_area),
            (PanelSide::Remote, self.sftp_remote_area),
        ] {
            if area.contains(pos) {
                let active_sftp = self
                    .tabs
                    .active()
                    .is_some_and(|tab| matches!(tab, Tab::Sftp(_)));
                if !active_sftp {
                    self.last_click = None;
                    return;
                }
                self.focus = FocusZone::Sftp;
                let mut clicked: Option<(usize, bool)> = None;
                if let Some(tab) = self.tabs.active_mut().and_then(Tab::as_sftp_mut) {
                    tab.state.active_side = side;
                    let row_offset = usize::from(row.saturating_sub(area.y));
                    let panel = tab.state.panel_mut(side);
                    let index = panel.scroll_offset + row_offset;
                    if index < panel.items.len() {
                        panel.selected_index = index;
                        let is_dir = panel.items[index].is_directory;
                        panel.ensure_visible();
                        clicked = Some((index, is_dir));
                    }
                }
                if let Some((index, is_dir)) = clicked {
                    if self.is_double_click(ClickTarget::SftpItem(side, index), now) && is_dir {
                        self.handle_sftp_binding(ActionId::SftpEnter);
                    }
                } else {
                    self.last_click = None;
                }
                return;
            }
        }
        self.last_click = None;
    }

    fn handle_left_drag(&mut self, col: u16, row: u16) {
        if let Some((start_col, start_width)) = self.divider_drag {
            let delta = i32::from(col) - i32::from(start_col);
            let requested = (i32::from(start_width) + delta).clamp(0, i32::from(u16::MAX)) as u16;
            let new_width = clamp_sidebar_width(requested, self.viewport.0);
            if new_width != self.sidebar_width {
                self.sidebar_width = new_width;
                self.on_resize(self.viewport.0, self.viewport.1);
            }
            return;
        }
        if let Some(((anchor, _), _)) = self.terminal_drag {
            let area = self.last_terminal_area;
            let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) else {
                return;
            };
            let col_local = col.clamp(area.x, area.right().saturating_sub(1)) - area.x;
            let row_local = row.clamp(area.y, area.bottom().saturating_sub(1)) - area.y;
            let current = (
                row_local.min(tab.term.rows().saturating_sub(1)),
                col_local.min(tab.term.cols().saturating_sub(1)),
            );
            tab.selection = Some((anchor, current));
            self.terminal_drag = Some(((anchor, current), (anchor, current)));
        }
    }

    fn handle_left_up(&mut self) {
        if self.divider_drag.take().is_some() {
            return;
        }
        if let Some(((anchor, last), _)) = self.terminal_drag.take() {
            let mut copied: Option<String> = None;
            if let Some(tab) = self.tabs.active_mut().and_then(Tab::as_terminal_mut) {
                if anchor == last {
                    tab.selection = None;
                } else {
                    tab.selection = Some((anchor, last));
                    copied = Some(tab.term.selection_text(anchor, last));
                }
            }
            if let Some(text) = copied {
                if !text.is_empty() {
                    if let Some(status) = copy_to_clipboard(self.clipboard.as_ref(), &text) {
                        self.set_status(status);
                    }
                }
            }
        }
    }

    fn handle_right_down(&mut self, col: u16, row: u16) {
        let pos: ratatui::layout::Position = (col, row).into();
        if self.last_terminal_area.contains(pos) {
            if matches!(self.tabs.active(), Some(Tab::Terminal(_))) {
                self.focus = FocusZone::Terminal;
                let connected = self
                    .tabs
                    .active()
                    .and_then(Tab::as_terminal)
                    .is_some_and(|tab| tab.state == SshConnectionState::Connected);
                if connected {
                    self.paste_from_clipboard();
                } else {
                    self.set_status(StatusMessage::warning("Not connected"));
                }
            }
            return;
        }
        if self.sftp_tab_area.contains(pos) {
            let can_paste = self
                .tabs
                .active()
                .and_then(Tab::as_sftp)
                .is_some_and(|tab| tab.state.cmd_mode);
            if can_paste {
                self.focus = FocusZone::Sftp;
                self.paste_from_clipboard();
            }
        }
    }

    fn handle_toolbar_action(&mut self, action: ToolbarAction) {
        match action {
            ToolbarAction::New => self.open_form(None),
            ToolbarAction::Edit => self.edit_selected(),
            ToolbarAction::Connect => self.connect_selected(),
            ToolbarAction::Delete => self.delete_selected(),
            ToolbarAction::Quit => self.request_quit(),
            ToolbarAction::Help => self.toggle_help(),
        }
    }

    // ------------------------------------------------------------------
    // Resize
    // ------------------------------------------------------------------

    pub fn on_resize(&mut self, cols: u16, rows: u16) {
        self.viewport = (cols, rows);
        self.sidebar_width = clamp_sidebar_width(self.sidebar_width, cols);
        self.ensure_sidebar_selection_visible();
        let (term_cols, term_rows) = Self::terminal_grid_size(self.viewport, self.sidebar_width);
        for tab in self.tabs.tabs_mut() {
            if let Tab::Terminal(tab) = tab {
                tab.term.resize(term_rows, term_cols);
                if tab.state == SshConnectionState::Connected {
                    if let Some(ssh) = &tab.ssh {
                        ssh.resize(term_cols, term_rows);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let mut cursor: Option<(u16, u16)> = None;
        frame.render_widget(
            CanvasWidget(|area: Rect, buf: &mut Buffer| {
                cursor = self.render(area, buf);
            }),
            area,
        );
        if let Some((x, y)) = cursor {
            frame.set_cursor_position((x, y));
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
        self.viewport = (area.width, area.height);
        buf.set_style(area, crate::ui::theme::base_style());
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let toolbar_area = Rect::new(area.x, area.y, area.width, 1.min(area.height));
        let status_area = Rect::new(
            area.x,
            area.bottom().saturating_sub(1),
            area.width,
            1.min(area.height),
        );
        let main_y = area.y + toolbar_area.height;
        let main_height = area
            .height
            .saturating_sub(toolbar_area.height + status_area.height);
        let main_area = Rect::new(area.x, main_y, area.width, main_height);
        let modal_open = self.form.is_some() || self.confirm.is_some() || self.help.is_some();

        self.toolbar_hits = draw_toolbar(
            toolbar_area,
            buf,
            if modal_open { None } else { Some(self.focus) },
        );
        self.sidebar_width = clamp_sidebar_width(self.sidebar_width, main_area.width);
        let sidebar_area = Rect::new(area.x, main_area.y, self.sidebar_width, main_area.height);
        let divider_area = Rect::new(
            area.x + self.sidebar_width,
            main_area.y,
            main_area.width.saturating_sub(self.sidebar_width).min(1),
            main_area.height,
        );
        let right_x = area.x + self.sidebar_width + divider_area.width;
        let right_area = Rect::new(
            right_x,
            main_area.y,
            main_area.right().saturating_sub(right_x),
            main_area.height,
        );
        self.sidebar_rect = sidebar_area;
        self.divider_rect = divider_area;
        if main_area.height > 0 {
            let sidebar_focused = self.focus == FocusZone::Sidebar && !modal_open;
            crate::ui::sidebar::draw_sidebar(
                sidebar_area,
                buf,
                &self.connections,
                self.selected_connection,
                &self.live_connections,
                sidebar_focused,
                &mut self.sidebar_scroll,
            );
            draw_divider(divider_area, buf);
        }

        // Right column: tab bar + content.
        let tab_bar_height = 1.min(right_area.height);
        let tab_bar_area = Rect::new(right_area.x, right_area.y, right_area.width, tab_bar_height);
        let content_area = Rect::new(
            right_area.x,
            right_area.y + tab_bar_height,
            right_area.width,
            right_area.height.saturating_sub(tab_bar_height),
        );
        let items: Vec<TabBarItem> = self
            .tabs
            .tabs()
            .iter()
            .map(|tab| TabBarItem {
                id: tab.id().to_string(),
                title: tab.title().to_string(),
            })
            .collect();
        self.tab_hits = draw_tab_bar(tab_bar_area, buf, &items, self.tabs.active_id());

        let mut cursor: Option<(u16, u16)> = None;
        self.sftp_tab_area = Rect::default();
        self.sftp_local_area = Rect::default();
        self.sftp_remote_area = Rect::default();
        self.last_terminal_area = Rect::default();

        if let Some(tab) = self.tabs.active_mut() {
            match tab {
                Tab::Terminal(tab) => {
                    let focused = self.focus == FocusZone::Terminal && !modal_open;
                    let layout = draw_terminal_panel(
                        content_area,
                        buf,
                        TerminalPanelParams {
                            state: tab.state,
                            host: &tab.config.host,
                            error: tab.last_error.as_deref(),
                            emulator: if tab.state == SshConnectionState::Connected {
                                Some(&tab.term)
                            } else {
                                None
                            },
                            selection: tab.selection,
                            focused,
                        },
                    );
                    self.last_terminal_area = layout.inner;
                    cursor = layout.cursor;
                }
                Tab::Sftp(tab) => {
                    let focused = self.focus == FocusZone::Sftp && !modal_open;
                    let info = draw_sftp_view(content_area, buf, &mut tab.state, focused);
                    self.sftp_tab_area = content_area;
                    self.sftp_local_area = info.local_inner;
                    self.sftp_remote_area = info.remote_inner;
                    // SFTP content is not a terminal: mouse/scroll handling
                    // must fall through to the SFTP panel hit areas.
                    self.last_terminal_area = Rect::default();
                    if focused {
                        cursor = info.cmd_cursor;
                    }
                }
            }
        } else {
            let idle_focused = self.focus == FocusZone::Terminal && !modal_open;
            draw_idle_panel(content_area, buf, self.idle_error.as_deref(), idle_focused);
            self.last_terminal_area = Rect::new(
                content_area.x + 1,
                content_area.y + 1,
                content_area.width.saturating_sub(2),
                content_area.height.saturating_sub(2),
            );
        }

        draw_status_bar(status_area, buf, &self.status);

        if let Some(form) = &self.form {
            self.form_hits = draw_connection_form(area, buf, form);
        }
        if let Some(confirm) = &self.confirm {
            self.confirm_hits = render_confirm_dialog(buf, area, &confirm.request, confirm.focused);
        }
        if let Some(help) = self.help.as_mut() {
            self.help_rect = draw_help_popup(area, buf, help);
            cursor = None;
        }
        if modal_open {
            cursor = None;
        }
        cursor
    }
}

/// Ergonomic key helper for tests: build a raw key from parts.
pub fn raw_key(name: &str, sequence: &str, ctrl: bool, shift: bool, meta: bool) -> RawKey {
    RawKey {
        name: name.to_string(),
        sequence: sequence.to_string(),
        ctrl,
        shift,
        meta,
        option: false,
    }
}

/// Default system clipboard factory used by `main`.
pub fn system_clipboard() -> Arc<dyn ClipboardOps> {
    Arc::new(SystemClipboard::new())
}
