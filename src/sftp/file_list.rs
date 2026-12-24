//! Local/remote directory listing helpers, sorting, formatting and Windows
//! system-file filtering.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Local};
use futures_util::stream::{self, StreamExt};

use super::types::FileItem;

/// Concurrent stat calls for local directories.
pub const LOCAL_STAT_CONCURRENCY: usize = 32;

/// Parse one `attrib` output line. The flag block must be split from the path
/// before checking for `S` so a drive letter like `S:` is not mistaken for the
/// System attribute.
pub fn parse_attrib_line(line: &str) -> Option<(String, bool)> {
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut path_index: Option<usize> = None;

    // Drive prefix `C:\` or `C:/`.
    for i in 0..bytes.len().saturating_sub(2) {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            path_index = Some(i);
            break;
        }
    }
    // UNC prefix `\\server`.
    if let Some(unc_rel) = trimmed.find("\\\\") {
        if path_index.is_none_or(|drive| unc_rel < drive) {
            path_index = Some(unc_rel);
        }
    }

    let path_index = path_index?;
    if path_index == 0 {
        return None;
    }
    let flags = &trimmed[..path_index];
    let file_path = &trimmed[path_index..];
    let name = file_path
        .split(['\\', '/'])
        .rfind(|part| !part.is_empty())?
        .to_string();
    if name.is_empty() {
        return None;
    }
    Some((name, flags.contains('S')))
}

/// Directories first, then case-insensitive name order with the original name
/// as a deterministic tie-breaker.
pub fn sort_file_items(items: &mut [FileItem]) {
    items.sort_by(|a, b| {
        b.is_directory
            .cmp(&a.is_directory)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// Format file size for display (1024-based, one decimal for K/M/G).
pub fn format_size(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}K", value / K)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1}M", value / (K * K))
    } else {
        format!("{:.1}G", value / (K * K * K))
    }
}

/// Format a unix timestamp as local `MM-DD HH:mm`.
pub fn format_time(ts: i64) -> String {
    let dt = DateTime::from_timestamp(ts, 0)
        .map(|utc| utc.with_timezone(&Local))
        .unwrap_or_else(|| {
            DateTime::from_timestamp(0, 0)
                .expect("epoch")
                .with_timezone(&Local)
        });
    dt.format("%m-%d %H:%M").to_string()
}

/// One rendered file row without the trailing newline.
pub fn format_file_line(item: &FileItem) -> String {
    let prefix = if item.is_directory { "/" } else { " " };
    let size_str = if item.is_directory {
        String::new()
    } else {
        format!(" {:>8}", format_size(item.size))
    };
    let time_str = if item.mtime != 0 {
        format!(" {}", format_time(item.mtime))
    } else {
        String::new()
    };
    format!(" {prefix}{}{size_str}{time_str} ", item.name)
}

#[cfg(windows)]
fn mode_is_system(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    meta.file_attributes() & FILE_ATTRIBUTE_SYSTEM != 0
}

#[cfg(not(windows))]
fn mode_is_system(_meta: &std::fs::Metadata) -> bool {
    // Non-Windows platforms have no DOS System attribute; gracefully show all.
    false
}

fn metadata_mode(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn metadata_mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn local_item_from_metadata(name: String, is_symlink: bool, meta: &std::fs::Metadata) -> FileItem {
    FileItem {
        name,
        is_directory: meta.is_dir(),
        is_file: meta.is_file(),
        is_symlink,
        size: meta.len(),
        mode: metadata_mode(meta),
        mtime: metadata_mtime(meta),
        longname: String::new(),
    }
}

async fn read_local_entry(
    dir: &Path,
    name: String,
    file_type: Option<std::fs::FileType>,
    hide_system: bool,
) -> Option<FileItem> {
    let full_path: PathBuf = dir.join(&name);
    let is_symlink = file_type.is_some_and(|ft| ft.is_symlink());

    match tokio::fs::metadata(&full_path).await {
        Ok(meta) => {
            if hide_system && mode_is_system(&meta) {
                return None;
            }
            Some(local_item_from_metadata(name, is_symlink, &meta))
        }
        Err(_) => {
            // stat() follows symlinks and fails for dangling links; fall back
            // to lstat/Dirent so the entry is still shown.
            match tokio::fs::symlink_metadata(&full_path).await {
                Ok(meta) => {
                    if hide_system && mode_is_system(&meta) {
                        return None;
                    }
                    Some(local_item_from_metadata(name, is_symlink, &meta))
                }
                Err(_) => Some(FileItem {
                    name,
                    is_directory: file_type.is_some_and(|ft| ft.is_dir()),
                    is_file: file_type.is_some_and(|ft| ft.is_file()),
                    is_symlink,
                    size: 0,
                    mode: 0,
                    mtime: 0,
                    longname: String::new(),
                }),
            }
        }
    }
}

/// Read local directory contents. Follows symlinks for classification and
/// hides Windows files with the System attribute when `hide_system` is set.
pub async fn read_local_dir(path: &str, hide_system: bool) -> Result<Vec<FileItem>, String> {
    let dir = Path::new(path);
    let mut reader = tokio::fs::read_dir(dir).await.map_err(|e| e.to_string())?;
    let mut pending: Vec<(String, Option<std::fs::FileType>)> = Vec::new();
    while let Some(entry) = reader.next_entry().await.map_err(|e| e.to_string())? {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "." || name == ".." {
            continue;
        }
        let file_type = entry.file_type().await.ok();
        pending.push((name, file_type));
    }

    let dir_owned = dir.to_path_buf();
    let items: Vec<Option<FileItem>> =
        stream::iter(pending.into_iter().map(|(name, file_type)| {
            let dir = dir_owned.clone();
            async move { read_local_entry(&dir, name, file_type, hide_system).await }
        }))
        .buffer_unordered(LOCAL_STAT_CONCURRENCY)
        .collect()
        .await;

    let mut items: Vec<FileItem> = items.into_iter().flatten().collect();
    sort_file_items(&mut items);
    Ok(items)
}

/// Synchronous local directory read used by simpler code paths/tests.
pub fn read_local_dir_blocking(path: &str, hide_system: bool) -> Result<Vec<FileItem>, String> {
    let dir = Path::new(path);
    let reader = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for entry in reader {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "." || name == ".." {
            continue;
        }
        let file_type = entry.file_type().ok();
        let is_symlink = file_type.is_some_and(|ft| ft.is_symlink());
        let full_path = entry.path();
        let meta_result =
            std::fs::metadata(&full_path).or_else(|_| std::fs::symlink_metadata(&full_path));
        match meta_result {
            Ok(meta) => {
                if hide_system && mode_is_system(&meta) {
                    continue;
                }
                items.push(local_item_from_metadata(name, is_symlink, &meta));
            }
            Err(_) => items.push(FileItem {
                name,
                is_directory: file_type.is_some_and(|ft| ft.is_dir()),
                is_file: file_type.is_some_and(|ft| ft.is_file()),
                is_symlink,
                size: 0,
                mode: 0,
                mtime: 0,
                longname: String::new(),
            }),
        }
    }
    sort_file_items(&mut items);
    Ok(items)
}
