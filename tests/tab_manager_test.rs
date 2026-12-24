use rust_ssh::app::tab_manager::{Tab, TabManager, TerminalTab};
use rust_ssh::types::{AuthType, ConnectionConfig};

fn tab(id: &str) -> Tab {
    let config = ConnectionConfig::new(id, id, "example.com", 22, "root", AuthType::Key);
    Tab::Terminal(TerminalTab::new(id, config, 24, 80))
}

#[test]
fn first_added_tab_becomes_active_and_ids_preserve_order() {
    let mut manager = TabManager::new();
    assert!(manager.is_empty());
    manager.add(tab("a"));
    manager.add(tab("b"));
    manager.add(tab("c"));
    assert_eq!(manager.len(), 3);
    assert_eq!(manager.ids(), vec!["a", "b", "c"]);
    assert_eq!(manager.active_id(), Some("a"));
    assert_eq!(manager.active().unwrap().title(), "SSH: root@example.com");
    assert_eq!(manager.get("b").unwrap().config().host, "example.com");
}

#[test]
fn switching_cycling_and_goto_update_active_tab() {
    let mut manager = TabManager::new();
    for id in ["a", "b", "c"] {
        manager.add(tab(id));
    }
    assert!(manager.set_active("b"));
    assert_eq!(manager.active_id(), Some("b"));
    assert!(!manager.set_active("missing"));
    assert_eq!(manager.active_id(), Some("b"));

    assert_eq!(manager.cycle_next().as_deref(), Some("c"));
    assert_eq!(manager.cycle_next().as_deref(), Some("a"));
    assert_eq!(manager.cycle_previous().as_deref(), Some("c"));
    assert_eq!(manager.goto_index(1).as_deref(), Some("b"));
    assert_eq!(manager.goto_index(9), None);
    assert_eq!(manager.active_id(), Some("b"));
}

#[test]
fn removing_inactive_tab_keeps_active_tab() {
    let mut manager = TabManager::new();
    for id in ["a", "b", "c"] {
        manager.add(tab(id));
    }
    manager.set_active("b");
    let removed = manager.remove("c").unwrap();
    assert_eq!(removed.tab.id(), "c");
    assert!(!removed.was_active);
    assert!(!removed.was_last);
    assert_eq!(removed.new_active.as_deref(), Some("b"));
    assert_eq!(manager.active_id(), Some("b"));
}

#[test]
fn removing_active_tab_selects_nearest_remaining_tab() {
    let mut manager = TabManager::new();
    for id in ["a", "b", "c"] {
        manager.add(tab(id));
    }
    manager.set_active("b");
    let removed = manager.remove("b").unwrap();
    assert!(removed.was_active);
    // Same index now points at "c".
    assert_eq!(removed.new_active.as_deref(), Some("c"));
    assert_eq!(manager.active_id(), Some("c"));

    // Removing the last tab in the list falls back to the previous one.
    let removed = manager.remove("c").unwrap();
    assert_eq!(removed.new_active.as_deref(), Some("a"));
    assert_eq!(manager.active_id(), Some("a"));
}

#[test]
fn removing_same_tab_twice_is_idempotent() {
    let mut manager = TabManager::new();
    manager.add(tab("a"));
    manager.add(tab("b"));
    manager.set_active("a");

    let first = manager.remove("a").unwrap();
    assert_eq!(first.tab.id(), "a");
    assert_eq!(manager.len(), 1);
    assert_eq!(manager.active_id(), Some("b"));

    assert!(manager.remove("a").is_none());
    assert_eq!(manager.len(), 1);
    assert_eq!(manager.active_id(), Some("b"));
}

#[test]
fn removing_last_tab_leaves_no_active_tab_and_returns_was_last() {
    let mut manager = TabManager::new();
    manager.add(tab("only"));
    let removed = manager.remove("only").unwrap();
    assert!(removed.was_active);
    assert!(removed.was_last);
    assert_eq!(removed.new_active, None);
    assert!(manager.is_empty());
    assert_eq!(manager.active_id(), None);
    assert!(manager.active().is_none());
    assert_eq!(manager.cycle_next(), None);
    assert_eq!(manager.cycle_previous(), None);
}

#[test]
fn clear_returns_every_tab_and_resets_active() {
    let mut manager = TabManager::new();
    manager.add(tab("a"));
    manager.add(tab("b"));
    let cleared = manager.clear();
    assert_eq!(cleared.len(), 2);
    assert!(manager.is_empty());
    assert_eq!(manager.active_id(), None);
    assert_eq!(cleared[0].id(), "a");
    assert_eq!(cleared[1].id(), "b");
}
