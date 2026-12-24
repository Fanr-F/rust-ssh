use std::collections::HashSet;

use rust_ssh::keymap::bindings::find_binding;
use rust_ssh::keymap::{
    binding_shortcut, build_docs, format_keys, format_pattern, matches_key, normalize_key,
    resolve_key, scopes_for_context, ActionId, FocusZone, Group, KeyContext, KeyPattern, Lang,
    NormalizedKey, RawKey, Scope,
};

fn raw(name: &str, sequence: &str) -> RawKey {
    RawKey::new(name, sequence)
}

fn key(name: &str) -> NormalizedKey {
    normalize_key(&raw(name, ""))
}

fn key_with(name: &str, ctrl: bool, shift: bool, meta: bool) -> NormalizedKey {
    let mut k = raw(name, "");
    k.ctrl = ctrl;
    k.shift = shift;
    k.meta = meta;
    normalize_key(&k)
}

#[test]
fn normalizes_xterm_alt_arrow_sequences_without_meta_flag() {
    let normalized = normalize_key(&raw("up", "\x1b[1;3A"));
    assert_eq!(
        normalized,
        NormalizedKey {
            name: "up".to_string(),
            ctrl: false,
            shift: false,
            meta: true,
            sequence: "\x1b[1;3A".to_string(),
            printable: false,
        }
    );
    for (seq, name) in [
        ("\x1b[1;3B", "down"),
        ("\x1b[1;3C", "right"),
        ("\x1b[1;3D", "left"),
    ] {
        let k = normalize_key(&raw("ignored", seq));
        assert_eq!(k.name, name);
        assert!(k.meta);
        assert!(!k.ctrl && !k.shift && !k.printable);
    }
}

#[test]
fn marks_plain_character_as_printable() {
    assert!(normalize_key(&raw("x", "x")).printable);
    assert!(normalize_key(&raw("space", " ")).printable);
    let mut shifted = raw("a", "A");
    shifted.shift = true;
    assert!(normalize_key(&shifted).printable);
}

#[test]
fn does_not_mark_ctrl_or_alt_combinations_as_printable() {
    let mut ctrl = raw("a", "\x01");
    ctrl.ctrl = true;
    assert!(!normalize_key(&ctrl).printable);
    let mut meta = raw("x", "x");
    meta.meta = true;
    assert!(!normalize_key(&meta).printable);
    let mut option = raw("x", "x");
    option.option = true;
    let normalized = normalize_key(&option);
    assert!(normalized.meta);
    assert!(!normalized.printable);
}

#[test]
fn matching_only_compares_declared_modifiers() {
    let plain_a = normalize_key(&raw("a", "a"));
    assert!(matches_key(
        &plain_a,
        &[KeyPattern {
            name: Some("a"),
            ..KeyPattern::any()
        }]
    ));
    let ctrl_a = KeyPattern {
        name: Some("a"),
        ctrl: Some(true),
        shift: None,
        meta: None,
        any: false,
    };
    assert!(!matches_key(&plain_a, &[ctrl_a]));

    let shifted_bare_f4 = key_with("f4", false, true, false);
    let bare_f4 = KeyPattern {
        name: Some("f4"),
        ctrl: Some(false),
        shift: Some(false),
        meta: Some(false),
        any: false,
    };
    assert!(!matches_key(&shifted_bare_f4, &[bare_f4]));
    assert!(matches_key(
        &key_with("f4", false, false, false),
        &[bare_f4]
    ));
}

#[test]
fn supports_multiple_equivalent_patterns() {
    let plain_a = normalize_key(&raw("a", "a"));
    assert!(matches_key(
        &plain_a,
        &[
            KeyPattern {
                name: Some("b"),
                ..KeyPattern::any()
            },
            KeyPattern {
                name: Some("a"),
                ..KeyPattern::any()
            }
        ]
    ));
}

#[test]
fn alt_arrow_sequences_resolve_to_tab_and_focus_actions() {
    let ctx = KeyContext::default();
    let alt_up = normalize_key(&raw("up", "\x1b[1;3A"));
    assert_eq!(
        find_binding(Scope::Global, &alt_up, &ctx).map(|b| b.id),
        Some(ActionId::TabPrev)
    );
    let alt_down = normalize_key(&raw("down", "\x1b[1;3B"));
    assert_eq!(
        find_binding(Scope::Global, &alt_down, &ctx).map(|b| b.id),
        Some(ActionId::TabNext)
    );
    let alt_left = normalize_key(&raw("left", "\x1b[1;3D"));
    assert_eq!(
        find_binding(Scope::Global, &alt_left, &ctx).map(|b| b.id),
        Some(ActionId::FocusSidebar)
    );
    let alt_right = normalize_key(&raw("right", "\x1b[1;3C"));
    assert_eq!(
        find_binding(Scope::Global, &alt_right, &ctx).map(|b| b.id),
        Some(ActionId::FocusTerminal)
    );
}

#[test]
fn f2_through_f12_goto_only_when_bare() {
    let ctx = KeyContext::default();
    for n in 2..=12 {
        let name = format!("f{n}");
        assert_eq!(
            find_binding(Scope::Global, &key_with(&name, false, false, false), &ctx).map(|b| b.id),
            Some(ActionId::TabGoto),
            "{name} bare should jump tabs"
        );
        for (ctrl, shift, meta) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert_eq!(
                find_binding(Scope::Global, &key_with(&name, ctrl, shift, meta), &ctx)
                    .map(|b| b.id),
                None,
                "{name} with modifiers must not jump tabs"
            );
        }
    }
}

#[test]
fn f_keys_beyond_f12_and_plain_f1_are_not_global_goto() {
    let ctx = KeyContext::default();
    assert!(find_binding(Scope::Global, &key("f13"), &ctx).is_none());
    assert!(find_binding(Scope::Global, &key("f1"), &ctx).is_none());
    assert_eq!(
        find_binding(Scope::System, &key("f1"), &ctx).map(|b| b.id),
        Some(ActionId::HelpToggle)
    );
}

#[test]
fn scope_priority_matches_documented_order() {
    let mut ctx = KeyContext::default();
    assert_eq!(
        scopes_for_context(&ctx),
        &[Scope::System, Scope::Global, Scope::Sidebar]
    );
    ctx.focus = FocusZone::Terminal;
    assert_eq!(
        scopes_for_context(&ctx),
        &[Scope::System, Scope::Global, Scope::Terminal]
    );
    ctx.focus = FocusZone::Sftp;
    assert_eq!(
        scopes_for_context(&ctx),
        &[Scope::System, Scope::Global, Scope::Sftp]
    );

    ctx.form_open = true;
    ctx.form_field = 0;
    assert_eq!(scopes_for_context(&ctx), &[Scope::System, Scope::Form]);

    ctx.confirm_open = true;
    assert_eq!(scopes_for_context(&ctx), &[Scope::System, Scope::Confirm]);

    ctx.help_open = true;
    assert_eq!(scopes_for_context(&ctx), &[Scope::System, Scope::Help]);
}

#[test]
fn system_bindings_work_in_modals_and_modal_keys_do_not_leak() {
    let ctrl_q = key_with("q", true, false, false);
    let f1 = key("f1");
    let esc = key("escape");

    let form_ctx = KeyContext {
        focus: FocusZone::Sidebar,
        form_open: true,
        form_field: 0,
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::System, &ctrl_q, &form_ctx).map(|b| b.id),
        Some(ActionId::AppQuit)
    );
    assert_eq!(
        find_binding(Scope::System, &f1, &form_ctx).map(|b| b.id),
        Some(ActionId::HelpToggle)
    );
    assert_eq!(
        find_binding(Scope::Form, &esc, &form_ctx).map(|b| b.id),
        Some(ActionId::FormCancel)
    );
    // Sidebar shortcuts must not resolve while the form modal is open, but do
    // resolve normally when the sidebar owns focus.
    assert!(resolve_key(&key("a"), &form_ctx).is_none());
    assert_eq!(
        resolve_key(&key("a"), &KeyContext::default()).map(|(_, b)| b.id),
        Some(ActionId::SidebarAdd)
    );

    let mut confirm_ctx = KeyContext {
        confirm_open: true,
        form_open: true,
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::Confirm, &esc, &confirm_ctx).map(|b| b.id),
        Some(ActionId::ConfirmCancel)
    );
    // Global and focus bindings are not in the confirm scope list.
    assert_eq!(
        find_binding(Scope::Confirm, &key("tab"), &confirm_ctx).map(|b| b.id),
        Some(ActionId::ConfirmNext)
    );
    confirm_ctx.confirm_open = false;
    assert!(find_binding(Scope::Form, &key("tab"), &confirm_ctx).is_some());
}

#[test]
fn sftp_escape_prefers_cancel_transfer_then_cancel_command_mode() {
    let esc = key("escape");
    let ctx_transfer = KeyContext {
        focus: FocusZone::Sftp,
        sftp_transferring: true,
        sftp_cmd_mode: true,
        active_tab_type: Some(rust_ssh::keymap::TabKind::Sftp),
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::Sftp, &esc, &ctx_transfer).map(|b| b.id),
        Some(ActionId::SftpCancelTransfer)
    );

    let ctx_cmd = KeyContext {
        sftp_transferring: false,
        sftp_cmd_mode: true,
        ..ctx_transfer.clone()
    };
    assert_eq!(
        find_binding(Scope::Sftp, &esc, &ctx_cmd).map(|b| b.id),
        Some(ActionId::SftpCmdCancel)
    );

    let ctx_browse = KeyContext {
        sftp_cmd_mode: false,
        sftp_transferring: false,
        ..ctx_transfer
    };
    assert_eq!(
        find_binding(Scope::Sftp, &esc, &ctx_browse).map(|b| b.id),
        None
    );
}

#[test]
fn sftp_enter_executes_in_command_mode_and_enters_in_browse_mode() {
    let enter = key("enter");
    let return_key = key("return");
    let cmd_ctx = KeyContext {
        focus: FocusZone::Sftp,
        sftp_cmd_mode: true,
        active_tab_type: Some(rust_ssh::keymap::TabKind::Sftp),
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::Sftp, &enter, &cmd_ctx).map(|b| b.id),
        Some(ActionId::SftpCmdExecute)
    );
    assert_eq!(
        find_binding(Scope::Sftp, &return_key, &cmd_ctx).map(|b| b.id),
        Some(ActionId::SftpCmdExecute)
    );

    let browse_ctx = KeyContext {
        sftp_cmd_mode: false,
        ..cmd_ctx
    };
    assert_eq!(
        find_binding(Scope::Sftp, &enter, &browse_ctx).map(|b| b.id),
        Some(ActionId::SftpEnter)
    );
    assert_eq!(
        find_binding(Scope::Sftp, &key("tab"), &browse_ctx).map(|b| b.id),
        Some(ActionId::SftpSwitchPanel)
    );
    assert_eq!(
        find_binding(
            Scope::Sftp,
            &key("tab"),
            &KeyContext {
                sftp_cmd_mode: true,
                ..browse_ctx.clone()
            }
        )
        .map(|b| b.id),
        Some(ActionId::SftpCmdComplete)
    );
}

#[test]
fn sftp_prefill_bindings_and_colon_require_no_ctrl_or_alt() {
    let browse_ctx = KeyContext {
        focus: FocusZone::Sftp,
        active_tab_type: Some(rust_ssh::keymap::TabKind::Sftp),
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::Sftp, &key_with("u", true, false, false), &browse_ctx).map(|b| b.id),
        Some(ActionId::SftpPrefillUpload)
    );
    assert_eq!(
        find_binding(Scope::Sftp, &key_with("d", true, false, false), &browse_ctx).map(|b| b.id),
        Some(ActionId::SftpPrefillDownload)
    );
    // In command mode Ctrl+U/D are not bound (they do not pre-fill).
    let cmd_ctx = KeyContext {
        sftp_cmd_mode: true,
        ..browse_ctx.clone()
    };
    assert!(find_binding(Scope::Sftp, &key_with("u", true, false, false), &cmd_ctx).is_none());

    assert_eq!(
        find_binding(Scope::Sftp, &key(":"), &browse_ctx).map(|b| b.id),
        Some(ActionId::SftpCommandMode)
    );
    assert!(find_binding(Scope::Sftp, &key_with(":", false, false, true), &browse_ctx).is_none());
}

#[test]
fn form_bindings_honor_field_conditions() {
    let ctx = |field: i32| KeyContext {
        form_open: true,
        form_field: field,
        ..Default::default()
    };
    let delete = key("delete");
    assert_eq!(
        find_binding(Scope::Form, &delete, &ctx(8)).map(|b| b.id),
        Some(ActionId::FormDelete)
    );
    assert!(find_binding(Scope::Form, &delete, &ctx(5)).is_none());

    let left = key("left");
    let right = key("right");
    assert_eq!(
        find_binding(Scope::Form, &left, &ctx(4)).map(|b| b.id),
        Some(ActionId::FormAuthKey)
    );
    assert_eq!(
        find_binding(Scope::Form, &right, &ctx(4)).map(|b| b.id),
        Some(ActionId::FormAuthPassword)
    );
    assert!(find_binding(Scope::Form, &left, &ctx(5)).is_none());
    assert!(find_binding(Scope::Form, &right, &ctx(0)).is_none());

    let tab = key_with("tab", false, false, false);
    let shift_tab = key_with("tab", false, true, false);
    assert_eq!(
        find_binding(Scope::Form, &tab, &ctx(0)).map(|b| b.id),
        Some(ActionId::FormNextField)
    );
    assert_eq!(
        find_binding(Scope::Form, &shift_tab, &ctx(0)).map(|b| b.id),
        Some(ActionId::FormPrevField)
    );
    assert_eq!(
        find_binding(Scope::Form, &key("down"), &ctx(0)).map(|b| b.id),
        Some(ActionId::FormFocusNext)
    );
    assert_eq!(
        find_binding(Scope::Form, &key("up"), &ctx(0)).map(|b| b.id),
        Some(ActionId::FormFocusPrev)
    );
}

#[test]
fn help_scrolls_and_any_other_key_closes_while_f1_is_system_toggle() {
    let ctx = KeyContext {
        help_open: true,
        ..Default::default()
    };
    assert_eq!(
        find_binding(Scope::Help, &key("up"), &ctx).map(|b| b.id),
        Some(ActionId::HelpScrollUp)
    );
    assert_eq!(
        find_binding(Scope::Help, &key("pageup"), &ctx).map(|b| b.id),
        Some(ActionId::HelpPageUp)
    );
    assert_eq!(
        find_binding(Scope::Help, &key("down"), &ctx).map(|b| b.id),
        Some(ActionId::HelpScrollDown)
    );
    assert_eq!(
        find_binding(Scope::Help, &key("pagedown"), &ctx).map(|b| b.id),
        Some(ActionId::HelpPageDown)
    );
    assert_eq!(
        find_binding(Scope::Help, &key_with("x", false, false, false), &ctx).map(|b| b.id),
        Some(ActionId::HelpClose)
    );
    assert_eq!(
        resolve_key(&key("f1"), &ctx).map(|(_, b)| b.id),
        Some(ActionId::HelpToggle)
    );
    assert_eq!(
        resolve_key(&key("escape"), &ctx).map(|(_, b)| b.id),
        Some(ActionId::HelpClose)
    );
}

#[test]
fn confirm_dialog_buttons_cycle_and_enter_is_confirm_binding() {
    let ctx = KeyContext {
        confirm_open: true,
        ..Default::default()
    };
    let tab = key_with("tab", false, false, false);
    let shift_tab = key_with("tab", false, true, false);
    assert_eq!(
        find_binding(Scope::Confirm, &tab, &ctx).map(|b| b.id),
        Some(ActionId::ConfirmNext)
    );
    assert_eq!(
        find_binding(Scope::Confirm, &key("right"), &ctx).map(|b| b.id),
        Some(ActionId::ConfirmNext)
    );
    assert_eq!(
        find_binding(Scope::Confirm, &shift_tab, &ctx).map(|b| b.id),
        Some(ActionId::ConfirmPrev)
    );
    assert_eq!(
        find_binding(Scope::Confirm, &key("left"), &ctx).map(|b| b.id),
        Some(ActionId::ConfirmPrev)
    );
    assert_eq!(
        find_binding(Scope::Confirm, &key("enter"), &ctx).map(|b| b.id),
        Some(ActionId::ConfirmConfirm)
    );
}

#[test]
fn no_copy_or_paste_key_binding_exists() {
    for binding in rust_ssh::keymap::BINDINGS {
        for pattern in binding.keys {
            let name = pattern.name.unwrap_or("");
            let is_copy_paste = matches!(name, "c" | "v")
                && (pattern.ctrl == Some(true)
                    || binding.id.as_str().contains("copy")
                    || binding.id.as_str().contains("paste"));
            assert!(
                !is_copy_paste,
                "unexpected copy/paste binding: {}",
                binding.id.as_str()
            );
        }
        assert!(!binding.id.as_str().contains("copy"));
        assert!(!binding.id.as_str().contains("paste"));
    }
}

#[test]
fn binding_table_has_unique_ids_and_tab_close_is_not_bound() {
    let mut ids = HashSet::new();
    for binding in rust_ssh::keymap::BINDINGS {
        assert!(
            ids.insert(binding.id.as_str()),
            "duplicate binding id {}",
            binding.id.as_str()
        );
        assert_ne!(
            binding.id,
            ActionId::TabClose,
            "tab.close must stay unbound"
        );
    }
    assert!(ActionId::from_str_id("tab.close").is_some());
}

#[test]
fn every_non_help_binding_appears_in_generated_docs() {
    let groups = build_docs(Lang::En);
    let all_text: Vec<String> = groups
        .iter()
        .flat_map(|g| g.rows.iter().map(|r| format!("{}|{}", r.keys, r.text)))
        .collect();

    for binding in rust_ssh::keymap::BINDINGS
        .iter()
        .filter(|b| b.scope != Scope::Help)
    {
        let keys = format_keys(binding.keys, binding.keys_override);
        let needle = format!("{keys}|{}", binding.en);
        assert!(
            all_text.contains(&needle),
            "missing docs row for {} ({needle})",
            binding.id.as_str()
        );
    }

    let group_order: Vec<Group> = groups.iter().map(|g| g.group).collect();
    let mut sorted = group_order.clone();
    sorted.sort_by_key(|g| Group::ORDER.iter().position(|x| x == g).unwrap());
    assert_eq!(group_order, sorted);

    let zh = build_docs(Lang::Zh);
    assert_eq!(zh.len(), groups.len());
    assert!(zh.iter().any(|g| g.title == "通用"));
}

#[test]
fn docs_include_sftp_commands_and_mouse_manual_entries() {
    let docs = build_docs(Lang::En);
    let sftp_commands = docs
        .iter()
        .find(|g| g.group == Group::SftpCommand)
        .expect("sftp commands group");
    for cmd in [
        "upload <src> [dest]",
        "download <src> [dest]",
        "mkdir <name>",
        "rm [path]",
        "mv <src> <dst>",
        "cd <path>",
        "refresh",
        "hidden [on|off]",
    ] {
        assert!(
            sftp_commands.rows.iter().any(|r| r.keys == cmd),
            "missing command {cmd}"
        );
    }
    let mouse = docs
        .iter()
        .find(|g| g.group == Group::Mouse)
        .expect("mouse group");
    assert!(mouse.rows.iter().any(|r| r.text.contains("Paste")));
    assert!(mouse
        .rows
        .iter()
        .any(|r| r.text.contains("Reveal password")));
}

#[test]
fn toolbar_hints_derive_from_binding_table() {
    for (id, expected) in [
        ("sidebar.add", "A"),
        ("sidebar.edit", "E"),
        ("sidebar.connect", "Enter"),
        ("sidebar.delete", "Delete"),
        ("app.quit", "Ctrl+Q"),
        ("help.toggle", "F1"),
    ] {
        assert_eq!(binding_shortcut(id), expected, "binding {id}");
    }
    assert_eq!(binding_shortcut("does.not.exist"), "?");
}

#[test]
fn format_pattern_handles_specials_and_any() {
    assert_eq!(format_pattern(&KeyPattern::any()), "Any key");
    assert_eq!(
        format_pattern(&KeyPattern {
            name: Some("up"),
            ctrl: Some(false),
            shift: Some(true),
            meta: Some(true),
            any: false,
        }),
        "Shift+Alt+↑"
    );
    assert_eq!(
        format_pattern(&rust_ssh::keymap::types::pat_ctrl("q")),
        "Ctrl+Q"
    );
    assert_eq!(
        format_pattern(&rust_ssh::keymap::types::pat("pageup")),
        "PageUp"
    );
    assert_eq!(format_pattern(&rust_ssh::keymap::types::pat("f12")), "F12");
}
