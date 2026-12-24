//! POSIX path helpers for the remote side of SFTP.
//!
//! Remote paths are always `/` separated, even when the local machine is
//! Windows, so these intentionally do not use `std::path::Path`.

/// Normalize a POSIX path (resolve `.`/`..`, collapse slashes, strip trailing
/// slashes except for root). Returns `.` for an empty relative path.
pub fn normalize_posix(input: &str) -> String {
    let absolute = input.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in input.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last() {
                    if *last != ".." {
                        parts.pop();
                    } else if !absolute {
                        parts.push("..");
                    }
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if absolute {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// Join and normalize POSIX path segments.
pub fn posix_join(base: &str, target: &str) -> String {
    if target.starts_with('/') {
        return normalize_posix(target);
    }
    let joined = match (base.is_empty(), target.is_empty()) {
        (true, true) => String::new(),
        (true, false) => target.to_string(),
        (false, true) => base.to_string(),
        (false, false) => format!("{}/{}", base.trim_end_matches('/'), target),
    };
    if joined.is_empty() {
        ".".to_string()
    } else {
        normalize_posix(&joined)
    }
}

/// Return the parent of an absolute remote path, or `None` at root.
pub fn remote_parent_path(current_path: &str) -> Option<String> {
    let normalized = normalize_posix(if current_path.is_empty() {
        "/"
    } else {
        current_path
    });
    let absolute = if normalized.starts_with('/') {
        normalized
    } else {
        format!("/{normalized}")
    };
    if absolute == "/" {
        return None;
    }
    let trimmed = absolute.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => Some("/".to_string()),
        Some(index) => Some(trimmed[..index].to_string()),
        None => None,
    }
}

/// Resolve a remote path against a base directory. Absolute targets win.
pub fn resolve_remote_path(base: &str, target: &str) -> String {
    if target.starts_with('/') {
        return normalize_posix(target);
    }
    let effective_base = if base.is_empty() { "/" } else { base };
    posix_join(effective_base, target)
}

/// Expand a leading `~` in a remote path. The caller supplies the remote home
/// directory (from SFTP `realpath(".")`). A trailing slash is preserved.
pub fn expand_remote_tilde(target: &str, home: &str) -> String {
    if home.is_empty() {
        return target.to_string();
    }
    if target == "~" {
        return normalize_posix(home);
    }
    let Some(rest) = target.strip_prefix("~/") else {
        return target.to_string();
    };
    let wants_trailing_separator = rest.ends_with('/');
    let joined = posix_join(home, rest);
    if wants_trailing_separator && !joined.ends_with('/') {
        format!("{joined}/")
    } else {
        joined
    }
}
