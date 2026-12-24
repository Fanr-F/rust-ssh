//! Tab collection, active-tab selection and shared tab data structures.

use std::collections::HashSet;

use super::tab_navigation::{next_tab_id, previous_tab_id};
use crate::sftp::client::SftpClient;
use crate::sftp::tab::SftpState;
use crate::ssh::alt_screen::AltScreenTracker;
use crate::ssh::connection::SshHandle;
use crate::ssh::types::SshConnectionState;
use crate::terminal::emulator::TerminalEmulator;
use crate::types::ConnectionConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Terminal,
    Sftp,
}

pub type Selection = ((u16, u16), (u16, u16));

pub struct TerminalTab {
    pub id: String,
    pub title: String,
    pub config: ConnectionConfig,
    pub term: TerminalEmulator,
    pub alt_screen: AltScreenTracker,
    pub state: SshConnectionState,
    pub last_error: Option<String>,
    pub ssh: Option<SshHandle>,
    pub selection: Option<Selection>,
}

impl TerminalTab {
    pub fn new(id: impl Into<String>, config: ConnectionConfig, rows: u16, cols: u16) -> Self {
        let title = format!("SSH: {}@{}", config.username, config.host);
        Self {
            id: id.into(),
            title,
            config,
            term: TerminalEmulator::new(rows, cols),
            alt_screen: AltScreenTracker::new(),
            state: SshConnectionState::Connecting,
            last_error: None,
            ssh: None,
            selection: None,
        }
    }
}

pub struct SftpTab {
    pub id: String,
    pub title: String,
    pub config: ConnectionConfig,
    pub client: SftpClient,
    pub state: SftpState,
}

impl SftpTab {
    pub fn new(
        id: impl Into<String>,
        config: ConnectionConfig,
        client: SftpClient,
        state: SftpState,
    ) -> Self {
        let title = format!("⇄ SFTP: {}@{}", config.username, config.host);
        Self {
            id: id.into(),
            title,
            config,
            client,
            state,
        }
    }
}

// The SFTP variant is larger than the terminal variant; tabs are long-lived
// and stored in one vector, so boxing would only add indirection.
#[allow(clippy::large_enum_variant)]
pub enum Tab {
    Terminal(TerminalTab),
    Sftp(SftpTab),
}

impl Tab {
    pub fn id(&self) -> &str {
        match self {
            Tab::Terminal(tab) => &tab.id,
            Tab::Sftp(tab) => &tab.id,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Tab::Terminal(tab) => &tab.title,
            Tab::Sftp(tab) => &tab.title,
        }
    }

    pub fn config(&self) -> &ConnectionConfig {
        match self {
            Tab::Terminal(tab) => &tab.config,
            Tab::Sftp(tab) => &tab.config,
        }
    }

    pub fn kind(&self) -> TabKind {
        match self {
            Tab::Terminal(_) => TabKind::Terminal,
            Tab::Sftp(_) => TabKind::Sftp,
        }
    }

    pub fn is_connected(&self) -> bool {
        match self {
            Tab::Terminal(tab) => tab.state == SshConnectionState::Connected,
            Tab::Sftp(tab) => !tab.state.destroyed,
        }
    }

    pub fn as_terminal(&self) -> Option<&TerminalTab> {
        match self {
            Tab::Terminal(tab) => Some(tab),
            Tab::Sftp(_) => None,
        }
    }

    pub fn as_terminal_mut(&mut self) -> Option<&mut TerminalTab> {
        match self {
            Tab::Terminal(tab) => Some(tab),
            Tab::Sftp(_) => None,
        }
    }

    pub fn as_sftp(&self) -> Option<&SftpTab> {
        match self {
            Tab::Sftp(tab) => Some(tab),
            Tab::Terminal(_) => None,
        }
    }

    pub fn as_sftp_mut(&mut self) -> Option<&mut SftpTab> {
        match self {
            Tab::Sftp(tab) => Some(tab),
            Tab::Terminal(_) => None,
        }
    }
}

pub struct RemovedTab {
    pub tab: Tab,
    pub was_active: bool,
    pub was_last: bool,
    pub new_active: Option<String>,
}

/// Owns the ordered tab list and active tab id. Removal picks the nearest
/// remaining tab (same index, else the previous last tab) and never leaves an
/// active id pointing at a missing tab.
pub struct TabManager {
    tabs: Vec<Tab>,
    active: Option<String>,
    closing: HashSet<String>,
}

impl Default for TabManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TabManager {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            closing: HashSet::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn ids(&self) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.id().to_string()).collect()
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut [Tab] {
        &mut self.tabs
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn get(&self, id: &str) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id() == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id() == id)
    }

    pub fn active(&self) -> Option<&Tab> {
        self.active.as_deref().and_then(|id| self.get(id))
    }

    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active.clone()?;
        self.get_mut(&id)
    }

    pub fn set_active(&mut self, id: &str) -> bool {
        if self.get(id).is_some() {
            self.active = Some(id.to_string());
            true
        } else {
            false
        }
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.active.as_deref() == Some(id)
    }

    /// Add a tab. The first tab added becomes active automatically.
    pub fn add(&mut self, tab: Tab) {
        if self.active.is_none() {
            self.active = Some(tab.id().to_string());
        }
        self.tabs.push(tab);
    }

    pub fn cycle_next(&mut self) -> Option<String> {
        let ids = self.ids();
        let next = next_tab_id(&ids, self.active.as_deref())?;
        self.active = Some(next.clone());
        Some(next)
    }

    pub fn cycle_previous(&mut self) -> Option<String> {
        let ids = self.ids();
        let previous = previous_tab_id(&ids, self.active.as_deref())?;
        self.active = Some(previous.clone());
        Some(previous)
    }

    pub fn goto_index(&mut self, index: usize) -> Option<String> {
        let ids = self.ids();
        let id = crate::app::tab_navigation::tab_id_at(&ids, index)?;
        self.active = Some(id.clone());
        Some(id)
    }

    /// Remove a tab and pick the nearest remaining active tab. Re-entrant
    /// removals for the same id are rejected via the `closing` set.
    pub fn remove(&mut self, id: &str) -> Option<RemovedTab> {
        if self.closing.contains(id) {
            return None;
        }
        let index = self.tabs.iter().position(|tab| tab.id() == id)?;
        self.closing.insert(id.to_string());
        let was_active = self.active.as_deref() == Some(id);
        let removed = self.tabs.remove(index);
        let was_last = self.tabs.is_empty();
        if was_active {
            if was_last {
                self.active = None;
            } else {
                let next_index = index.min(self.tabs.len() - 1);
                self.active = Some(self.tabs[next_index].id().to_string());
            }
        }
        let new_active = self.active.clone();
        self.closing.remove(id);
        Some(RemovedTab {
            tab: removed,
            was_active,
            was_last,
            new_active,
        })
    }

    /// Detach all tabs (shutdown) and return them for parallel disconnects.
    pub fn clear(&mut self) -> Vec<Tab> {
        self.active = None;
        self.closing.clear();
        std::mem::take(&mut self.tabs)
    }

    pub fn has_pending_close(&self, id: &str) -> bool {
        self.closing.contains(id)
    }
}
