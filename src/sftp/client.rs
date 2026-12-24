//! SFTP client wrapper over an injectable `SftpBackend`.
//!
//! `SftpBackend` lets tests run the complete readdir/symlink/transfer logic
//! against an in-memory filesystem; the production backend (`RusshSftpBackend`)
//! lives in `ssh::connection` and talks to a real SFTP subsystem.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::join_all;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::command::remote_join;
use super::file_list::sort_file_items;
use super::paths::normalize_posix;
use super::types::{FileItem, RemoteEntry, RemoteMeta};
use crate::logging::log_debug;

/// Streaming transfer buffer size (64 KiB).
pub const TRANSFER_BUFFER_SIZE: usize = 64 * 1024;

#[async_trait]
pub trait SftpBackend: Send + Sync {
    async fn realpath(&self, path: &str) -> Result<String, String>;
    async fn read_dir(&self, path: &str) -> Result<Vec<RemoteEntry>, String>;
    async fn stat(&self, path: &str) -> Result<RemoteMeta, String>;
    async fn mkdir(&self, path: &str) -> Result<(), String>;
    async fn rmdir(&self, path: &str) -> Result<(), String>;
    async fn unlink(&self, path: &str) -> Result<(), String>;
    async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String>;
    async fn open_read(&self, path: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, String>;
    async fn open_write(&self, path: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>, String>;
    async fn close(&self);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransferError::Cancelled => f.write_str("Transfer cancelled"),
            TransferError::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for TransferError {}

pub fn is_transfer_cancelled(err: &TransferError) -> bool {
    matches!(err, TransferError::Cancelled)
}

/// High-level SFTP operations shared by the SFTP tab and tests.
#[derive(Clone)]
pub struct SftpClient {
    backend: Arc<dyn SftpBackend>,
}

impl SftpClient {
    pub fn new(backend: Arc<dyn SftpBackend>) -> Self {
        Self { backend }
    }

    pub fn from_backend<B: SftpBackend + 'static>(backend: B) -> Self {
        Self::new(Arc::new(backend))
    }

    pub fn backend(&self) -> Arc<dyn SftpBackend> {
        self.backend.clone()
    }

    pub async fn realpath(&self, path: &str) -> Result<String, String> {
        self.backend.realpath(path).await
    }

    /// Raw directory entries (unfiltered, unsorted). Used by completion.
    pub async fn read_raw(&self, path: &str) -> Result<Vec<RemoteEntry>, String> {
        self.backend.read_dir(path).await
    }

    /// List a directory. Dot entries are filtered out, symlinks resolved via
    /// stat when possible (falling back to the link's own attributes), then
    /// sorted directories-first / case-insensitive.
    pub async fn readdir(&self, path: &str) -> Result<Vec<FileItem>, String> {
        let raw = self.backend.read_dir(path).await?;
        let mut items: Vec<FileItem> = raw
            .into_iter()
            .filter(|entry| entry.name != "." && entry.name != "..")
            .map(|entry| FileItem {
                name: entry.name,
                is_directory: entry.is_dir,
                is_file: entry.is_file,
                is_symlink: entry.is_symlink,
                size: entry.size,
                mode: entry.mode,
                mtime: entry.mtime,
                longname: entry.longname,
            })
            .collect();

        // SSH_FXP_READDIR reports a symlink's own mode, so a symlink to a
        // directory looks like a non-directory. Resolve those targets once.
        let full_paths: Vec<Option<String>> = items
            .iter()
            .map(|item| {
                if item.is_symlink {
                    Some(remote_join(path, &item.name))
                } else {
                    None
                }
            })
            .collect();
        let lookups = full_paths.into_iter().map(|maybe_path| async move {
            match maybe_path {
                Some(full) => Some((full.clone(), self.backend.stat(&full).await)),
                None => None,
            }
        });
        let resolutions: Vec<Option<(String, Result<RemoteMeta, String>)>> =
            join_all(lookups).await;

        for (item, resolution) in items.iter_mut().zip(resolutions) {
            let Some((full, result)) = resolution else {
                continue;
            };
            match result {
                Ok(target) => {
                    item.is_directory = target.is_dir;
                    item.is_file = target.is_file;
                    item.size = target.size;
                    item.mode = target.mode;
                }
                Err(err) => {
                    log_debug("sftp", &format!("Could not resolve symlink {full}: {err}"));
                }
            }
        }

        sort_file_items(&mut items);
        Ok(items)
    }

    pub async fn stat(&self, path: &str) -> Result<RemoteMeta, String> {
        self.backend.stat(path).await
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.backend.mkdir(path).await
    }

    pub async fn rmdir(&self, path: &str) -> Result<(), String> {
        self.backend.rmdir(path).await
    }

    pub async fn unlink(&self, path: &str) -> Result<(), String> {
        self.backend.unlink(path).await
    }

    pub async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.backend.rename(old_path, new_path).await
    }

    /// Upload a local file to the remote path with progress and cancellation.
    ///
    /// On cancellation or write failure the partially written remote file is
    /// removed (best-effort unlink). If the signal is already cancelled, no
    /// remote file is opened at all.
    pub async fn upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        cancel: &CancellationToken,
        on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<(), TransferError> {
        if cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let total = tokio::fs::metadata(local_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let mut source = tokio::fs::File::open(local_path)
            .await
            .map_err(|e| TransferError::Failed(e.to_string()))?;
        if cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let mut target = match self.backend.open_write(remote_path).await {
            Ok(writer) => writer,
            Err(err) => return Err(TransferError::Failed(err)),
        };

        let mut buffer = vec![0u8; TRANSFER_BUFFER_SIZE];
        let mut transferred = 0u64;
        loop {
            if cancel.is_cancelled() {
                drop(target);
                let _ = self.backend.unlink(remote_path).await;
                return Err(TransferError::Cancelled);
            }
            let read_result = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(target);
                    let _ = self.backend.unlink(remote_path).await;
                    return Err(TransferError::Cancelled);
                }
                result = source.read(&mut buffer) => result,
            };
            let read = match read_result {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    drop(target);
                    let _ = self.backend.unlink(remote_path).await;
                    return Err(TransferError::Failed(err.to_string()));
                }
            };
            let write_result = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(target);
                    let _ = self.backend.unlink(remote_path).await;
                    return Err(TransferError::Cancelled);
                }
                result = target.write_all(&buffer[..read]) => result,
            };
            if let Err(err) = write_result {
                drop(target);
                let _ = self.backend.unlink(remote_path).await;
                return Err(TransferError::Failed(err.to_string()));
            }
            transferred += read as u64;
            on_progress(transferred, total);
        }

        if let Err(err) = target.shutdown().await {
            drop(target);
            let _ = self.backend.unlink(remote_path).await;
            return Err(TransferError::Failed(err.to_string()));
        }
        drop(target);
        on_progress(transferred, total);
        Ok(())
    }

    /// Download a remote file to the local path with progress and cancellation.
    /// Cancellation or write failure removes the partial local file.
    pub async fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        cancel: &CancellationToken,
        on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<(), TransferError> {
        if cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let total = self
            .backend
            .stat(remote_path)
            .await
            .map(|m| m.size)
            .unwrap_or(0);
        let mut source = self
            .backend
            .open_read(remote_path)
            .await
            .map_err(TransferError::Failed)?;
        if cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !parent.exists() {
                // Match `createWriteStream` failure semantics: do not invent
                // parent directories silently.
                return Err(TransferError::Failed(format!(
                    "No such file or directory: {}",
                    parent.display()
                )));
            }
        }
        let mut target = tokio::fs::File::create(local_path)
            .await
            .map_err(|e| TransferError::Failed(e.to_string()))?;

        let cleanup_local = || async {
            let _ = tokio::fs::remove_file(local_path).await;
        };

        let mut buffer = vec![0u8; TRANSFER_BUFFER_SIZE];
        let mut transferred = 0u64;
        loop {
            if cancel.is_cancelled() {
                drop(target);
                cleanup_local().await;
                return Err(TransferError::Cancelled);
            }
            let read_result = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(target);
                    cleanup_local().await;
                    return Err(TransferError::Cancelled);
                }
                result = source.read(&mut buffer) => result,
            };
            let read = match read_result {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    drop(target);
                    cleanup_local().await;
                    return Err(TransferError::Failed(err.to_string()));
                }
            };
            let write_result = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(target);
                    cleanup_local().await;
                    return Err(TransferError::Cancelled);
                }
                result = target.write_all(&buffer[..read]) => result,
            };
            if let Err(err) = write_result {
                drop(target);
                cleanup_local().await;
                return Err(TransferError::Failed(err.to_string()));
            }
            transferred += read as u64;
            on_progress(transferred, total);
        }

        if let Err(err) = target.shutdown().await {
            drop(target);
            cleanup_local().await;
            return Err(TransferError::Failed(err.to_string()));
        }
        drop(target);
        on_progress(transferred, total);
        Ok(())
    }

    pub async fn close(&self) {
        self.backend.close().await;
    }
}

/// Canonicalize a remote path purely for display/equality (no filesystem).
pub fn canonical_remote_path(path: &str) -> String {
    normalize_posix(path)
}
