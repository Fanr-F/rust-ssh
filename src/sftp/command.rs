//! SFTP command-line lexer, path resolution and completion scopes.
//!
//! Local paths follow the host platform (Windows drive letters, UNC, both
//! slash styles and `~`); remote paths are strictly POSIX.

use std::path::{Component, Path, PathBuf};

use super::paths::{posix_join, resolve_remote_path};
use super::types::PanelSide;

pub const KNOWN_COMMANDS: [&str; 8] = [
    "upload", "download", "mkdir", "rm", "mv", "cd", "refresh", "hidden",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommand {
    pub command: String,
    pub args: Vec<String>,
}

/// Split an SFTP command line into command + arguments.
///
/// Supports single/double quotes and backslash escaping. Unquoted backslashes
/// are literal unless they escape whitespace, a quote or another backslash, so
/// Windows paths such as `C:\tmp\a.txt` survive unchanged.
pub fn parse_command(input: &str) -> ParsedCommand {
    let tokens = tokenize(input.trim());
    let mut iter = tokens.into_iter();
    let command = iter.next().unwrap_or_default();
    let args = iter.collect();
    ParsedCommand { command, args }
}

fn tokenize(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();

        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            } else {
                current.push(ch);
            }
            in_token = true;
            i += 1;
            continue;
        }

        if quote == Some('"') {
            if ch == '"' {
                quote = None;
            } else if ch == '\\' && matches!(next, Some('"') | Some('\\')) {
                current.push(next.expect("matched Some"));
                i += 1;
            } else {
                current.push(ch);
            }
            in_token = true;
            i += 1;
            continue;
        }

        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            in_token = true;
            i += 1;
            continue;
        }

        if ch == '\\' {
            if let Some(next_ch) = next {
                if next_ch.is_whitespace() || next_ch == '"' || next_ch == '\'' || next_ch == '\\' {
                    current.push(next_ch);
                    i += 2;
                    in_token = true;
                    continue;
                }
            }
            current.push('\\');
            in_token = true;
            i += 1;
            continue;
        }

        if ch.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            i += 1;
            continue;
        }

        current.push(ch);
        in_token = true;
        i += 1;
    }

    if in_token {
        tokens.push(current);
    }
    tokens
}

/// Command-name completions for the first token.
pub fn complete_command_name(token: &str) -> Vec<&'static str> {
    KNOWN_COMMANDS
        .iter()
        .copied()
        .filter(|command| command.starts_with(token))
        .collect()
}

fn clean_local(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let is_abs = is_absolute_path_buf(path);
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !is_abs {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn is_absolute_path_buf(path: &Path) -> bool {
    path.is_absolute() || path.has_root()
}

fn local_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return if path.is_empty() {
            String::new()
        } else {
            path.to_string()
        };
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

/// Whether a local path is absolute, including Windows drive paths and UNC
/// paths (`\\server\share`) even when running the pure helpers on another OS.
pub fn is_absolute_local_path(target: &str) -> bool {
    if target.starts_with("\\\\") || target.starts_with("//") {
        return true;
    }
    let bytes = target.as_bytes();
    let has_drive_root = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if has_drive_root {
        return true;
    }
    if cfg!(windows) {
        target.starts_with('\\') || target.starts_with('/')
    } else {
        target.starts_with('/')
    }
}

/// Resolve a local path against a base directory. Absolute targets win.
pub fn resolve_local_path(base: &str, target: &str) -> String {
    let path = if is_absolute_local_path(target) {
        PathBuf::from(target)
    } else {
        Path::new(base).join(target)
    };
    clean_local(&path).to_string_lossy().to_string()
}

/// Expand a leading `~` in a local path. A trailing separator is preserved.
pub fn expand_local_tilde(target: &str, home: &str) -> String {
    if home.is_empty() {
        return target.to_string();
    }
    if target == "~" {
        return home.to_string();
    }
    let rest = if let Some(rest) = target.strip_prefix("~/") {
        rest
    } else if let Some(rest) = target.strip_prefix("~\\") {
        rest
    } else {
        return target.to_string();
    };
    let wants_trailing_separator = rest.ends_with('/') || rest.ends_with('\\');
    let joined = clean_local(&Path::new(home).join(rest))
        .to_string_lossy()
        .to_string();
    if wants_trailing_separator && !(joined.ends_with('/') || joined.ends_with('\\')) {
        format!("{joined}{}", std::path::MAIN_SEPARATOR)
    } else {
        joined
    }
}

/// Resolve a path for whichever panel is active.
pub fn resolve_command_path(
    side: PanelSide,
    local_base: &str,
    remote_base: &str,
    target: &str,
) -> String {
    match side {
        PanelSide::Local => resolve_local_path(local_base, target),
        PanelSide::Remote => resolve_remote_path(remote_base, target),
    }
}

pub fn remote_basename(path: &str) -> String {
    path.split('/')
        .rfind(|part| !part.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string())
}

/// Last path segment for display.
pub fn path_display_name(side: PanelSide, path: &str) -> String {
    match side {
        PanelSide::Local => {
            let trimmed = path.trim_end_matches(['/', '\\']);
            if trimmed.is_empty() {
                path.to_string()
            } else {
                trimmed
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(trimmed)
                    .to_string()
            }
        }
        PanelSide::Remote => remote_basename(path),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedUpload {
    pub local_path: String,
    pub remote_path: String,
    pub file_name: String,
}

/// Remote destination for `upload <local> [remote]`.
pub fn resolve_upload_target(
    remote_cwd: &str,
    source: &str,
    raw_dest: Option<&str>,
) -> ResolvedUpload {
    let file_name = local_basename(source);
    let is_default_dest = matches!(raw_dest, None | Some("") | Some(".") | Some("./"));
    let remote_path = if is_default_dest {
        resolve_remote_path(remote_cwd, &file_name)
    } else {
        let dest = raw_dest.unwrap_or_default();
        let resolved = resolve_remote_path(remote_cwd, dest);
        if has_trailing_separator(dest) {
            resolve_remote_path(&resolved, &file_name)
        } else {
            resolved
        }
    };
    ResolvedUpload {
        local_path: source.to_string(),
        remote_path,
        file_name,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDownload {
    pub remote_path: String,
    pub local_path: String,
    pub file_name: String,
}

/// Local destination for `download <remote> [local]`.
pub fn resolve_download_target(
    local_cwd: &str,
    source: &str,
    raw_dest: Option<&str>,
) -> ResolvedDownload {
    let file_name = remote_basename(source);
    let is_default_dest = matches!(
        raw_dest,
        None | Some("") | Some(".") | Some("./") | Some(".\\")
    );
    let local_path = if is_default_dest {
        resolve_local_path(local_cwd, &file_name)
    } else {
        let dest = raw_dest.unwrap_or_default();
        let resolved = resolve_local_path(local_cwd, dest);
        if has_trailing_separator(dest) {
            resolve_local_path(&resolved, &file_name)
        } else {
            resolved
        }
    };
    ResolvedDownload {
        remote_path: source.to_string(),
        local_path,
        file_name,
    }
}

/// Destination for `mkdir <name>` on the active panel.
pub fn resolve_mkdir_target(
    side: PanelSide,
    local_cwd: &str,
    remote_cwd: &str,
    name: &str,
) -> String {
    match side {
        PanelSide::Local => clean_local(&Path::new(local_cwd).join(name))
            .to_string_lossy()
            .to_string(),
        PanelSide::Remote => resolve_remote_path(remote_cwd, name),
    }
}

/// Whether `candidate` is `parent` itself or lives below it.
pub fn is_same_or_descendant_path(side: PanelSide, parent: &str, candidate: &str) -> bool {
    if parent == candidate {
        return true;
    }
    match side {
        PanelSide::Remote => {
            let parent = parent.trim_end_matches('/');
            if parent.is_empty() {
                candidate.starts_with('/')
            } else {
                candidate
                    .strip_prefix(parent)
                    .is_some_and(|rest| rest.starts_with('/'))
            }
        }
        PanelSide::Local => {
            let parent = parent.trim_end_matches(['/', '\\']);
            let candidate_trimmed = candidate.trim_end_matches(['/', '\\']);
            if parent == candidate_trimmed {
                return true;
            }
            let Some(rest) = candidate_trimmed.strip_prefix(parent) else {
                return false;
            };
            rest.starts_with(['/', '\\'])
        }
    }
}

/// Whether a destination argument ends with a directory separator.
pub fn has_trailing_separator(path: &str) -> bool {
    path.ends_with('/') || path.ends_with('\\')
}

/// Longest common prefix shared by every name.
pub fn common_prefix(names: &[String]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for name in &names[1..] {
        let chars: Vec<char> = name.chars().collect();
        let mut len = 0;
        while len < prefix.len() && len < chars.len() && prefix[len] == chars[len] {
            len += 1;
        }
        prefix.truncate(len);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionScope {
    /// Directory whose entries should be listed.
    pub directory: String,
    /// Name prefix to match inside that directory.
    pub prefix: String,
    /// Text before the prefix (including the separator), reused when completing.
    pub token_prefix: String,
}

/// Split a partially typed path token into directory, name prefix and the
/// text before the prefix.
pub fn resolve_completion_scope(
    side: PanelSide,
    current_path: &str,
    token: &str,
) -> CompletionScope {
    let last_sep: Option<usize> = match side {
        PanelSide::Local => token
            .char_indices()
            .filter(|(_, ch)| *ch == '/' || *ch == '\\')
            .map(|(idx, _)| idx)
            .next_back(),
        PanelSide::Remote => token.rfind('/'),
    };
    let Some(idx) = last_sep else {
        return CompletionScope {
            directory: current_path.to_string(),
            prefix: token.to_string(),
            token_prefix: String::new(),
        };
    };
    let token_dir = &token[..idx];
    let prefix = &token[idx + 1..];
    let sep_len = token[idx..].chars().next().map(char::len_utf8).unwrap_or(1);
    let token_prefix = &token[..idx + sep_len];

    let directory = match side {
        PanelSide::Local => {
            if is_absolute_local_path(token_dir) {
                token_dir.to_string()
            } else {
                clean_local(&Path::new(current_path).join(token_dir))
                    .to_string_lossy()
                    .to_string()
            }
        }
        PanelSide::Remote => {
            if token_dir.starts_with('/') {
                token_dir.to_string()
            } else {
                resolve_remote_path(current_path, token_dir)
            }
        }
    };

    CompletionScope {
        directory,
        prefix: prefix.to_string(),
        token_prefix: token_prefix.to_string(),
    }
}

/// Join a remote directory and a file name (POSIX).
pub fn remote_join(dir: &str, name: &str) -> String {
    posix_join(if dir.is_empty() { "/" } else { dir }, name)
}
