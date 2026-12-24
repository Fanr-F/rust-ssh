use rust_ssh::app::tab_navigation::{next_tab_id, previous_tab_id, tab_id_at, tab_id_at_signed};

fn ids(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn reads_ids_by_index_with_bounds_checks() {
    let list = ids(&["a", "b"]);
    assert_eq!(tab_id_at(&list, 0).as_deref(), Some("a"));
    assert_eq!(tab_id_at(&list, 1).as_deref(), Some("b"));
    assert_eq!(tab_id_at(&list, 2), None);
    assert_eq!(tab_id_at(&[], 0), None);
    assert_eq!(tab_id_at_signed(&list, -1), None);
    assert_eq!(tab_id_at_signed(&list, 1).as_deref(), Some("b"));
}

#[test]
fn cycles_forward_and_wraps() {
    let list = ids(&["a", "b", "c"]);
    assert_eq!(next_tab_id(&list, Some("a")).as_deref(), Some("b"));
    assert_eq!(next_tab_id(&list, Some("b")).as_deref(), Some("c"));
    assert_eq!(next_tab_id(&list, Some("c")).as_deref(), Some("a"));
    assert_eq!(next_tab_id(&list, None).as_deref(), Some("a"));
    assert_eq!(next_tab_id(&list, Some("missing")).as_deref(), Some("a"));
    assert_eq!(next_tab_id(&[], Some("a")), None);
    assert_eq!(
        next_tab_id(&ids(&["only"]), Some("only")).as_deref(),
        Some("only")
    );
}

#[test]
fn cycles_backward_and_wraps() {
    let list = ids(&["a", "b", "c"]);
    assert_eq!(previous_tab_id(&list, Some("c")).as_deref(), Some("b"));
    assert_eq!(previous_tab_id(&list, Some("b")).as_deref(), Some("a"));
    assert_eq!(previous_tab_id(&list, Some("a")).as_deref(), Some("c"));
    assert_eq!(previous_tab_id(&list, None).as_deref(), Some("c"));
    assert_eq!(previous_tab_id(&[], None), None);
    assert_eq!(
        previous_tab_id(&ids(&["only"]), Some("only")).as_deref(),
        Some("only")
    );
}
