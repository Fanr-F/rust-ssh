use std::path::{Path, PathBuf};

use rust_ssh::sftp::command::{
    common_prefix, complete_command_name, expand_local_tilde, has_trailing_separator,
    is_absolute_local_path, is_same_or_descendant_path, parse_command, path_display_name,
    remote_basename, resolve_command_path, resolve_completion_scope, resolve_download_target,
    resolve_local_path, resolve_mkdir_target, resolve_upload_target, KNOWN_COMMANDS,
};
use rust_ssh::sftp::types::PanelSide;

#[test]
fn splits_commands_and_collapses_whitespace() {
    let parsed = parse_command("  upload   a.txt   /tmp/b.txt ");
    assert_eq!(parsed.command, "upload");
    assert_eq!(parsed.args, vec!["a.txt", "/tmp/b.txt"]);

    let empty = parse_command("");
    assert_eq!(empty.command, "");
    assert!(empty.args.is_empty());

    let spaces = parse_command("   \t  ");
    assert_eq!(spaces.command, "");
    assert!(spaces.args.is_empty());
}

#[test]
fn supports_quoted_arguments_and_preserves_empty_tokens() {
    let parsed = parse_command("upload \"my file.txt\" \"docs/my dir/\"");
    assert_eq!(parsed.args, vec!["my file.txt", "docs/my dir/"]);

    let single = parse_command("mkdir 'a b'");
    assert_eq!(single.command, "mkdir");
    assert_eq!(single.args, vec!["a b"]);

    let empty_arg = parse_command("upload \"\" dest");
    assert_eq!(empty_arg.args, vec!["", "dest"]);

    let adjacent = parse_command("upload a\"b c\"d");
    assert_eq!(adjacent.args, vec!["ab cd"]);
}

#[test]
fn supports_backslash_escapes_without_breaking_windows_paths() {
    let escaped = parse_command("upload my\\ file.txt dest");
    assert_eq!(escaped.args, vec!["my file.txt", "dest"]);

    let windows = parse_command("upload C:\\tmp\\a.txt dest");
    assert_eq!(windows.args, vec!["C:\\tmp\\a.txt", "dest"]);

    let quoted_windows = parse_command("upload \"C:\\tmp\\a b.txt\"");
    assert_eq!(quoted_windows.args, vec!["C:\\tmp\\a b.txt"]);

    let quoted_escapes = parse_command("upload \"a \\\"quoted\\\" name\"");
    assert_eq!(quoted_escapes.args, vec!["a \"quoted\" name"]);

    let double_backslash = parse_command("upload \"a\\\\b\"");
    assert_eq!(double_backslash.args, vec!["a\\b"]);

    let quote_escape = parse_command("upload a\\ b\\'c");
    assert_eq!(quote_escape.args, vec!["a b'c"]);

    // A backslash before an ordinary character stays literal, including at EOL.
    assert_eq!(parse_command("upload a\\tb").args, vec!["a\\tb"]);
    assert_eq!(parse_command("upload abc\\").args, vec!["abc\\"]);
}

#[test]
fn treats_an_unterminated_quote_as_the_rest_of_the_line() {
    let parsed = parse_command("upload \"unterminated");
    assert_eq!(parsed.command, "upload");
    assert_eq!(parsed.args, vec!["unterminated"]);

    let single = parse_command("mkdir 'still open");
    assert_eq!(single.args, vec!["still open"]);
}

#[test]
fn handles_unicode_arguments() {
    let parsed = parse_command("upload \"中文 文件.txt\" /远程/目录/");
    assert_eq!(parsed.args, vec!["中文 文件.txt", "/远程/目录/"]);
}

#[test]
fn completes_command_names_by_prefix() {
    assert_eq!(complete_command_name("m"), vec!["mkdir", "mv"]);
    assert_eq!(complete_command_name("down"), vec!["download"]);
    assert_eq!(complete_command_name("nope"), Vec::<&str>::new());
    assert_eq!(complete_command_name(""), KNOWN_COMMANDS.to_vec());
}

#[test]
fn resolves_upload_destinations_against_remote_cwd() {
    let target = resolve_upload_target("/home/me", "C:\\tmp\\a.txt", None);
    assert_eq!(target.local_path, "C:\\tmp\\a.txt");
    assert_eq!(target.remote_path, "/home/me/a.txt");
    assert_eq!(target.file_name, "a.txt");

    let renamed = resolve_upload_target("/home/me", "a.txt", Some("./b.txt"));
    assert_eq!(renamed.remote_path, "/home/me/b.txt");

    let dotted = resolve_upload_target("/home/me", "a.txt", Some("."));
    assert_eq!(dotted.remote_path, "/home/me/a.txt");

    let slash_dot = resolve_upload_target("/home/me", "a.txt", Some("./"));
    assert_eq!(slash_dot.remote_path, "/home/me/a.txt");

    let absolute = resolve_upload_target("/home/me", "a.txt", Some("/srv/data.txt"));
    assert_eq!(absolute.remote_path, "/srv/data.txt");
}

#[test]
fn treats_trailing_separator_upload_destinations_as_directories() {
    let target = resolve_upload_target("/home/me", "a.txt", Some("docs/"));
    assert_eq!(target.remote_path, "/home/me/docs/a.txt");
    let absolute = resolve_upload_target("/home/me", "a.txt", Some("/srv/inbox/"));
    assert_eq!(absolute.remote_path, "/srv/inbox/a.txt");
    let nested = resolve_upload_target("/home/me", "dir/a.txt", Some("../out/"));
    assert_eq!(nested.remote_path, "/home/out/a.txt");
    assert_eq!(nested.file_name, "a.txt");
}

#[test]
fn resolves_download_destinations_against_local_cwd() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_str = cwd.path().to_string_lossy().to_string();

    let target = resolve_download_target(&cwd_str, "/remote/a.txt", None);
    assert_eq!(target.remote_path, "/remote/a.txt");
    assert_eq!(target.file_name, "a.txt");
    assert_eq!(PathBuf::from(&target.local_path), cwd.path().join("a.txt"));

    for default_dest in [Some("."), Some("./"), Some(".\\")] {
        let t = resolve_download_target(&cwd_str, "/remote/a.txt", default_dest);
        assert_eq!(PathBuf::from(&t.local_path), cwd.path().join("a.txt"));
    }

    let renamed = resolve_download_target(&cwd_str, "/remote/a.txt", Some("renamed.txt"));
    assert_eq!(
        PathBuf::from(&renamed.local_path),
        cwd.path().join("renamed.txt")
    );
}

#[test]
fn treats_trailing_separator_download_destinations_as_directories() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd_str = cwd.path().to_string_lossy().to_string();

    let target = resolve_download_target(&cwd_str, "/remote/a.txt", Some("dir/"));
    assert_eq!(
        PathBuf::from(&target.local_path),
        cwd.path().join("dir").join("a.txt")
    );

    let abs = tempfile::tempdir().unwrap();
    let abs_dest = format!("{}/", abs.path().to_string_lossy());
    let target = resolve_download_target(&cwd_str, "/remote/a.txt", Some(&abs_dest));
    assert_eq!(PathBuf::from(&target.local_path), abs.path().join("a.txt"));
}

#[test]
fn expands_a_leading_local_tilde() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().to_string();
    assert_eq!(expand_local_tilde("~", &home_str), home_str);
    assert_eq!(
        expand_local_tilde("~/docs", &home_str),
        PathBuf::from(&home_str).join("docs").to_string_lossy()
    );
    assert_eq!(
        expand_local_tilde("~\\docs", &home_str),
        PathBuf::from(&home_str).join("docs").to_string_lossy()
    );
    assert_eq!(expand_local_tilde("/etc/hosts", &home_str), "/etc/hosts");
    assert_eq!(expand_local_tilde("relative", &home_str), "relative");
    assert_eq!(expand_local_tilde("~other/docs", &home_str), "~other/docs");
    assert_eq!(expand_local_tilde("~", ""), "~");

    let trailing = expand_local_tilde("~/docs/", &home_str);
    assert!(trailing.ends_with('/') || trailing.ends_with('\\'));
    assert!(PathBuf::from(&trailing).ends_with("docs"));
}

#[test]
fn resolves_mkdir_on_both_panels() {
    let local = tempfile::tempdir().unwrap();
    let local_base = local.path().to_string_lossy().to_string();
    assert_eq!(
        PathBuf::from(resolve_mkdir_target(
            PanelSide::Local,
            &local_base,
            "/remote",
            "logs"
        )),
        local.path().join("logs")
    );
    assert_eq!(
        resolve_mkdir_target(PanelSide::Remote, &local_base, "/remote", "logs"),
        "/remote/logs"
    );
    assert_eq!(
        resolve_mkdir_target(PanelSide::Remote, "/base", "/remote", "/abs/logs"),
        "/abs/logs"
    );
}

#[test]
fn resolves_command_paths_with_the_right_separator_rules() {
    let local_base = tempfile::tempdir().unwrap();
    let local_base_str = local_base.path().to_string_lossy().to_string();
    assert_eq!(
        PathBuf::from(resolve_command_path(
            PanelSide::Local,
            &local_base_str,
            "/remote",
            "child"
        )),
        local_base.path().join("child")
    );
    assert_eq!(
        resolve_command_path(PanelSide::Remote, "/base", "/remote", "../x"),
        "/x"
    );
    assert_eq!(
        resolve_command_path(PanelSide::Remote, "/base", "/remote", "child"),
        "/remote/child"
    );
}

#[test]
fn detects_remote_and_local_basenames_and_display_names() {
    assert_eq!(remote_basename("/home/me/file.txt"), "file.txt");
    assert_eq!(remote_basename("/"), "/");
    assert_eq!(remote_basename("plain"), "plain");
    assert_eq!(
        path_display_name(PanelSide::Remote, "/home/me/file.txt"),
        "file.txt"
    );
    assert_eq!(
        path_display_name(PanelSide::Local, "C:\\tmp\\file.txt"),
        "file.txt"
    );
    assert_eq!(path_display_name(PanelSide::Local, "/a/b/"), "b");
}

#[test]
fn rejects_moving_a_directory_into_itself() {
    assert!(is_same_or_descendant_path(PanelSide::Remote, "/a", "/a"));
    assert!(is_same_or_descendant_path(PanelSide::Remote, "/a", "/a/b"));
    assert!(!is_same_or_descendant_path(PanelSide::Remote, "/a", "/ab"));
    assert!(!is_same_or_descendant_path(PanelSide::Remote, "/a/b", "/a"));

    assert!(is_same_or_descendant_path(
        PanelSide::Local,
        "C:\\a",
        "C:\\a"
    ));
    assert!(is_same_or_descendant_path(
        PanelSide::Local,
        "C:\\a",
        "C:\\a\\b"
    ));
    assert!(!is_same_or_descendant_path(
        PanelSide::Local,
        "C:\\a",
        "C:\\ab"
    ));
}

#[test]
fn recognises_trailing_separators_for_directory_intent() {
    assert!(has_trailing_separator("dir/"));
    assert!(has_trailing_separator("dir\\"));
    assert!(!has_trailing_separator("dir"));
    assert!(!has_trailing_separator(""));
}

#[test]
fn computes_shared_prefixes() {
    let names = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        common_prefix(&names(&["file-1", "file-2", "file-3"])),
        "file-"
    );
    assert_eq!(common_prefix(&names(&["a", "b"])), "");
    assert_eq!(common_prefix(&names(&[])), "");
    assert_eq!(common_prefix(&names(&["only"])), "only");
    assert_eq!(common_prefix(&names(&["中文一", "中文二"])), "中文");
}

#[test]
fn resolves_completion_scopes_for_remote_and_local_paths() {
    let remote_relative = resolve_completion_scope(PanelSide::Remote, "/home/me", "src/fi");
    assert_eq!(remote_relative.directory, "/home/me/src");
    assert_eq!(remote_relative.prefix, "fi");
    assert_eq!(remote_relative.token_prefix, "src/");

    let remote_absolute = resolve_completion_scope(PanelSide::Remote, "/home/me", "/etc/ho");
    assert_eq!(remote_absolute.directory, "/etc");
    assert_eq!(remote_absolute.prefix, "ho");
    assert_eq!(remote_absolute.token_prefix, "/etc/");

    let remote_plain = resolve_completion_scope(PanelSide::Remote, "/home/me", "plain");
    assert_eq!(remote_plain.directory, "/home/me");
    assert_eq!(remote_plain.prefix, "plain");
    assert_eq!(remote_plain.token_prefix, "");

    let remote_nested = resolve_completion_scope(PanelSide::Remote, "/home/me", "a/b/c");
    assert_eq!(remote_nested.directory, "/home/me/a/b");
    assert_eq!(remote_nested.prefix, "c");
    assert_eq!(remote_nested.token_prefix, "a/b/");
}

#[test]
fn completes_local_relative_paths_by_joining_the_panel_cwd() {
    let base = tempfile::tempdir().unwrap();
    let base_str = base.path().to_string_lossy().to_string();
    let scope = resolve_completion_scope(PanelSide::Local, &base_str, "docs/re");
    assert_eq!(PathBuf::from(&scope.directory), base.path().join("docs"));
    assert_eq!(scope.prefix, "re");
    assert_eq!(scope.token_prefix, "docs/");
}

#[test]
fn completes_local_absolute_paths_without_joining_panel_cwd() {
    let scope = resolve_completion_scope(PanelSide::Local, "/base", "/etc/ho");
    assert_eq!(scope.directory, "/etc");
    assert_eq!(scope.prefix, "ho");
    assert_eq!(scope.token_prefix, "/etc/");

    // Also verifies on Windows via drive letters.
    let drive = resolve_completion_scope(PanelSide::Local, "/base", "D:\\foo\\ba");
    assert_eq!(drive.directory, "D:\\foo");
    assert_eq!(drive.prefix, "ba");
    assert_eq!(drive.token_prefix, "D:\\foo\\");

    assert!(is_absolute_local_path("/etc"));
    assert!(is_absolute_local_path("D:\\foo"));
    assert!(is_absolute_local_path("D:/foo"));
    assert!(!is_absolute_local_path("relative/path"));
    assert!(!is_absolute_local_path("C:relative"));
}

#[test]
fn recognises_unc_paths_as_absolute() {
    let scope = resolve_completion_scope(PanelSide::Local, "/base", "\\\\server\\share\\fo");
    assert_eq!(scope.directory, "\\\\server\\share");
    assert_eq!(scope.prefix, "fo");
    assert_eq!(scope.token_prefix, "\\\\server\\share\\");
    assert!(is_absolute_local_path("\\\\server\\share"));
    assert!(is_absolute_local_path("\\\\server\\share\\dir"));
}

#[test]
fn local_resolve_handles_parent_and_dot_segments() {
    let base = tempfile::tempdir().unwrap();
    let nested = base.path().join("a").join("b");
    let base_str = base.path().to_string_lossy().to_string();
    let resolved = resolve_local_path(&base_str, "a/c/../b");
    assert_eq!(PathBuf::from(resolved), nested);
    let abs = std::path::absolute(Path::new("/x")).unwrap_or_else(|_| PathBuf::from("/x"));
    assert!(!resolve_local_path(&base_str, &abs.to_string_lossy()).is_empty());
}
