use rust_ssh::sftp::paths::{expand_remote_tilde, remote_parent_path, resolve_remote_path};

#[test]
fn remote_parent_path_handles_root_top_level_nested_and_trailing_slash() {
    assert_eq!(remote_parent_path("/"), None);
    assert_eq!(remote_parent_path(""), None);
    assert_eq!(remote_parent_path("/home"), Some("/".to_string()));
    assert_eq!(remote_parent_path("/home/user"), Some("/home".to_string()));
    assert_eq!(remote_parent_path("/home/user/"), Some("/home".to_string()));
    assert_eq!(
        remote_parent_path("/home/user///"),
        Some("/home".to_string())
    );
    assert_eq!(remote_parent_path("home/user"), Some("/home".to_string()));
    assert_eq!(remote_parent_path("/a/b/c/../d"), Some("/a/b".to_string()));
}

#[test]
fn resolve_remote_path_joins_relative_and_keeps_absolute_targets() {
    assert_eq!(resolve_remote_path("/home/user", "docs"), "/home/user/docs");
    assert_eq!(
        resolve_remote_path("/home/user/", "docs"),
        "/home/user/docs"
    );
    assert_eq!(resolve_remote_path("/home/user", "/etc/ssh"), "/etc/ssh");
    assert_eq!(resolve_remote_path("/home/user", "../other"), "/home/other");
    assert_eq!(
        resolve_remote_path("/home/user", "./docs//sub/"),
        "/home/user/docs/sub"
    );
    assert_eq!(resolve_remote_path("", "docs"), "/docs");
    assert_eq!(resolve_remote_path("/", "docs"), "/docs");
    assert_eq!(resolve_remote_path("/home/user", ""), "/home/user");
    assert_eq!(resolve_remote_path("/home/user", "/a/../../b"), "/b");
}

#[test]
fn expand_remote_tilde_expands_and_preserves_trailing_separator() {
    assert_eq!(expand_remote_tilde("~", "/home/me"), "/home/me");
    assert_eq!(expand_remote_tilde("~/docs", "/home/me"), "/home/me/docs");
    assert_eq!(expand_remote_tilde("~/docs/", "/home/me"), "/home/me/docs/");
    assert_eq!(expand_remote_tilde("~/", "/home/me"), "/home/me");
    assert_eq!(
        expand_remote_tilde("~other/docs", "/home/me"),
        "~other/docs"
    );
    assert_eq!(expand_remote_tilde("/etc/ssh", "/home/me"), "/etc/ssh");
    assert_eq!(
        expand_remote_tilde("relative/path", "/home/me"),
        "relative/path"
    );
    assert_eq!(expand_remote_tilde("~", ""), "~");
    assert_eq!(expand_remote_tilde("~/docs/", ""), "~/docs/");
}
