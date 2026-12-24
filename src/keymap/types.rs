//! Keymap data model shared by the matcher, bindings table, help popup and
//! generated documentation.

/// Where keyboard focus currently is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FocusZone {
    Sidebar,
    Terminal,
    Sftp,
}

impl FocusZone {
    pub fn as_str(self) -> &'static str {
        match self {
            FocusZone::Sidebar => "sidebar",
            FocusZone::Terminal => "terminal",
            FocusZone::Sftp => "sftp",
        }
    }
}

/// Active tab kind, used by key context predicates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Terminal,
    Sftp,
}

/// Binding scopes in lookup priority order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    System,
    Help,
    Form,
    Confirm,
    Global,
    Sidebar,
    Terminal,
    Sftp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    General,
    Sidebar,
    Terminal,
    Sftp,
    SftpPrompt,
    SftpCommand,
    Form,
    Confirm,
    Mouse,
}

impl Group {
    pub const ORDER: [Group; 9] = [
        Group::General,
        Group::Sidebar,
        Group::Terminal,
        Group::Sftp,
        Group::SftpPrompt,
        Group::SftpCommand,
        Group::Form,
        Group::Confirm,
        Group::Mouse,
    ];

    pub fn title(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Group::General, Lang::En) => "General",
            (Group::General, Lang::Zh) => "通用",
            (Group::Sidebar, Lang::En) => "Sidebar",
            (Group::Sidebar, Lang::Zh) => "侧边栏",
            (Group::Terminal, Lang::En) => "Terminal",
            (Group::Terminal, Lang::Zh) => "终端",
            (Group::Sftp, Lang::En) => "SFTP",
            (Group::Sftp, Lang::Zh) => "SFTP",
            (Group::SftpPrompt, Lang::En) => "SFTP Command Line",
            (Group::SftpPrompt, Lang::Zh) => "SFTP 命令行编辑",
            (Group::SftpCommand, Lang::En) => "SFTP Commands",
            (Group::SftpCommand, Lang::Zh) => "SFTP 命令",
            (Group::Form, Lang::En) => "Form",
            (Group::Form, Lang::Zh) => "表单",
            (Group::Confirm, Lang::En) => "Confirmation",
            (Group::Confirm, Lang::Zh) => "确认对话框",
            (Group::Mouse, Lang::En) => "Mouse",
            (Group::Mouse, Lang::Zh) => "鼠标",
        }
    }

    pub fn note(self, lang: Lang) -> Option<&'static str> {
        match (self, lang) {
            (Group::SftpPrompt, Lang::En) => {
                Some("Only active after pressing `:` to enter command mode.")
            }
            (Group::SftpPrompt, Lang::Zh) => Some("仅在按 `:` 进入命令模式后有效。"),
            (Group::SftpCommand, Lang::En) => Some(
                "Command mode is persistent — Enter executes but stays in the prompt, Esc exits. Paths may be quoted and support backslash escapes.",
            ),
            (Group::SftpCommand, Lang::Zh) => Some(
                "命令模式常驻：Enter 执行后留在命令行，Esc 退出。路径可加引号并支持反斜杠转义。",
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

/// A single key pattern. `None` modifiers are wildcards (not checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPattern {
    pub name: Option<&'static str>,
    pub ctrl: Option<bool>,
    pub shift: Option<bool>,
    pub meta: Option<bool>,
    pub any: bool,
}

impl KeyPattern {
    pub const fn any() -> Self {
        Self {
            name: None,
            ctrl: None,
            shift: None,
            meta: None,
            any: true,
        }
    }
}

pub const fn pat(name: &'static str) -> KeyPattern {
    KeyPattern {
        name: Some(name),
        ctrl: None,
        shift: None,
        meta: None,
        any: false,
    }
}

/// Bare key: no Ctrl / Shift / Alt.
pub const fn pat_bare(name: &'static str) -> KeyPattern {
    KeyPattern {
        name: Some(name),
        ctrl: Some(false),
        shift: Some(false),
        meta: Some(false),
        any: false,
    }
}

pub const fn pat_ctrl(name: &'static str) -> KeyPattern {
    KeyPattern {
        name: Some(name),
        ctrl: Some(true),
        shift: None,
        meta: None,
        any: false,
    }
}

pub const fn pat_meta(name: &'static str) -> KeyPattern {
    KeyPattern {
        name: Some(name),
        ctrl: None,
        shift: None,
        meta: Some(true),
        any: false,
    }
}

/// No Ctrl and no Alt (Shift is not constrained).
pub const fn pat_no_ctrl_meta(name: &'static str) -> KeyPattern {
    KeyPattern {
        name: Some(name),
        ctrl: Some(false),
        shift: None,
        meta: Some(false),
        any: false,
    }
}

pub const fn pat_tab(shift: bool) -> KeyPattern {
    KeyPattern {
        name: Some("tab"),
        ctrl: None,
        shift: Some(shift),
        meta: None,
        any: false,
    }
}

/// Raw key information normalized from the terminal frontend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawKey {
    pub name: String,
    pub sequence: String,
    pub ctrl: bool,
    pub shift: bool,
    pub meta: bool,
    pub option: bool,
}

impl RawKey {
    pub fn new(name: impl Into<String>, sequence: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            sequence: sequence.into(),
            ctrl: false,
            shift: false,
            meta: false,
            option: false,
        }
    }
}

/// Normalized key used for pattern matching and input encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedKey {
    pub name: String,
    pub ctrl: bool,
    pub shift: bool,
    pub meta: bool,
    pub sequence: String,
    pub printable: bool,
}

/// Runtime context used by `when` predicates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyContext {
    pub focus: FocusZone,
    pub help_open: bool,
    pub form_open: bool,
    pub confirm_open: bool,
    pub sftp_cmd_mode: bool,
    pub sftp_transferring: bool,
    /// Logical form field index; -1 when no form is open.
    pub form_field: i32,
    pub active_tab_type: Option<TabKind>,
}

impl Default for KeyContext {
    fn default() -> Self {
        Self {
            focus: FocusZone::Sidebar,
            help_open: false,
            form_open: false,
            confirm_open: false,
            sftp_cmd_mode: false,
            sftp_transferring: false,
            form_field: -1,
            active_tab_type: None,
        }
    }
}

/// Every action id in the system. Binding ids are type checked against this
/// enum so a typo in the table is a compile error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionId {
    AppQuit,
    HelpToggle,
    TabClose,
    TabPrev,
    TabNext,
    TabGoto,
    SftpOpen,
    FocusSidebar,
    FocusTerminal,
    SidebarUp,
    SidebarDown,
    SidebarConnect,
    SidebarAdd,
    SidebarEdit,
    SidebarDelete,
    TerminalPageUp,
    TerminalPageDown,
    SftpCancelTransfer,
    SftpCmdExecute,
    SftpCmdCancel,
    SftpCmdHistoryPrev,
    SftpCmdHistoryNext,
    SftpCmdBackspace,
    SftpCmdLeft,
    SftpCmdRight,
    SftpCmdHome,
    SftpCmdEnd,
    SftpCmdComplete,
    SftpPageUp,
    SftpPageDown,
    SftpSwitchPanel,
    SftpUp,
    SftpDown,
    SftpEnter,
    SftpParent,
    SftpCommandMode,
    SftpPrefillUpload,
    SftpPrefillDownload,
    FormCancel,
    FormSubmit,
    FormDelete,
    FormNextField,
    FormPrevField,
    FormFocusNext,
    FormFocusPrev,
    FormAuthKey,
    FormAuthPassword,
    ConfirmCancel,
    ConfirmConfirm,
    ConfirmNext,
    ConfirmPrev,
    HelpScrollUp,
    HelpPageUp,
    HelpScrollDown,
    HelpPageDown,
    HelpClose,
}

impl ActionId {
    pub fn as_str(self) -> &'static str {
        use ActionId::*;
        match self {
            AppQuit => "app.quit",
            HelpToggle => "help.toggle",
            TabClose => "tab.close",
            TabPrev => "tab.prev",
            TabNext => "tab.next",
            TabGoto => "tab.goto",
            SftpOpen => "sftp.open",
            FocusSidebar => "focus.sidebar",
            FocusTerminal => "focus.terminal",
            SidebarUp => "sidebar.up",
            SidebarDown => "sidebar.down",
            SidebarConnect => "sidebar.connect",
            SidebarAdd => "sidebar.add",
            SidebarEdit => "sidebar.edit",
            SidebarDelete => "sidebar.delete",
            TerminalPageUp => "terminal.pageUp",
            TerminalPageDown => "terminal.pageDown",
            SftpCancelTransfer => "sftp.cancelTransfer",
            SftpCmdExecute => "sftp.cmd.execute",
            SftpCmdCancel => "sftp.cmd.cancel",
            SftpCmdHistoryPrev => "sftp.cmd.historyPrev",
            SftpCmdHistoryNext => "sftp.cmd.historyNext",
            SftpCmdBackspace => "sftp.cmd.backspace",
            SftpCmdLeft => "sftp.cmd.left",
            SftpCmdRight => "sftp.cmd.right",
            SftpCmdHome => "sftp.cmd.home",
            SftpCmdEnd => "sftp.cmd.end",
            SftpCmdComplete => "sftp.cmd.complete",
            SftpPageUp => "sftp.pageUp",
            SftpPageDown => "sftp.pageDown",
            SftpSwitchPanel => "sftp.switchPanel",
            SftpUp => "sftp.up",
            SftpDown => "sftp.down",
            SftpEnter => "sftp.enter",
            SftpParent => "sftp.parent",
            SftpCommandMode => "sftp.commandMode",
            SftpPrefillUpload => "sftp.prefillUpload",
            SftpPrefillDownload => "sftp.prefillDownload",
            FormCancel => "form.cancel",
            FormSubmit => "form.submit",
            FormDelete => "form.delete",
            FormNextField => "form.nextField",
            FormPrevField => "form.prevField",
            FormFocusNext => "form.focusNext",
            FormFocusPrev => "form.focusPrev",
            FormAuthKey => "form.authKey",
            FormAuthPassword => "form.authPassword",
            ConfirmCancel => "confirm.cancel",
            ConfirmConfirm => "confirm.confirm",
            ConfirmNext => "confirm.next",
            ConfirmPrev => "confirm.prev",
            HelpScrollUp => "help.scrollUp",
            HelpPageUp => "help.pageUp",
            HelpScrollDown => "help.scrollDown",
            HelpPageDown => "help.pageDown",
            HelpClose => "help.close",
        }
    }

    pub fn from_str_id(id: &str) -> Option<Self> {
        ALL_ACTION_IDS.iter().copied().find(|a| a.as_str() == id)
    }
}

const ALL_ACTION_IDS: &[ActionId] = &[
    ActionId::AppQuit,
    ActionId::HelpToggle,
    ActionId::TabClose,
    ActionId::TabPrev,
    ActionId::TabNext,
    ActionId::TabGoto,
    ActionId::SftpOpen,
    ActionId::FocusSidebar,
    ActionId::FocusTerminal,
    ActionId::SidebarUp,
    ActionId::SidebarDown,
    ActionId::SidebarConnect,
    ActionId::SidebarAdd,
    ActionId::SidebarEdit,
    ActionId::SidebarDelete,
    ActionId::TerminalPageUp,
    ActionId::TerminalPageDown,
    ActionId::SftpCancelTransfer,
    ActionId::SftpCmdExecute,
    ActionId::SftpCmdCancel,
    ActionId::SftpCmdHistoryPrev,
    ActionId::SftpCmdHistoryNext,
    ActionId::SftpCmdBackspace,
    ActionId::SftpCmdLeft,
    ActionId::SftpCmdRight,
    ActionId::SftpCmdHome,
    ActionId::SftpCmdEnd,
    ActionId::SftpCmdComplete,
    ActionId::SftpPageUp,
    ActionId::SftpPageDown,
    ActionId::SftpSwitchPanel,
    ActionId::SftpUp,
    ActionId::SftpDown,
    ActionId::SftpEnter,
    ActionId::SftpParent,
    ActionId::SftpCommandMode,
    ActionId::SftpPrefillUpload,
    ActionId::SftpPrefillDownload,
    ActionId::FormCancel,
    ActionId::FormSubmit,
    ActionId::FormDelete,
    ActionId::FormNextField,
    ActionId::FormPrevField,
    ActionId::FormFocusNext,
    ActionId::FormFocusPrev,
    ActionId::FormAuthKey,
    ActionId::FormAuthPassword,
    ActionId::ConfirmCancel,
    ActionId::ConfirmConfirm,
    ActionId::ConfirmNext,
    ActionId::ConfirmPrev,
    ActionId::HelpScrollUp,
    ActionId::HelpPageUp,
    ActionId::HelpScrollDown,
    ActionId::HelpPageDown,
    ActionId::HelpClose,
];

pub type WhenFn = fn(&KeyContext) -> bool;

/// One row of the single source of truth binding table.
#[derive(Clone, Copy)]
pub struct Binding {
    pub id: ActionId,
    pub scope: Scope,
    pub keys: &'static [KeyPattern],
    pub group: Group,
    pub en: &'static str,
    pub zh: &'static str,
    /// Display override for a range of keys such as `F2-F12`.
    pub keys_override: Option<&'static str>,
    pub owner_component: bool,
    pub when: Option<WhenFn>,
}

/// Documentation-only row (commands/mouse) that has no key binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManualEntry {
    pub group: Group,
    pub keys: &'static str,
    pub keys_zh: Option<&'static str>,
    pub en: &'static str,
    pub zh: &'static str,
}

pub fn binding_shortcut(id: &str) -> String {
    match crate::keymap::bindings::BINDINGS
        .iter()
        .find(|b| b.id.as_str() == id)
    {
        Some(binding) => crate::keymap::matcher::format_keys(binding.keys, binding.keys_override),
        None => "?".to_string(),
    }
}
