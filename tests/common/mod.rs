#![allow(dead_code)]

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use rust_ssh::app::clipboard::{ClipboardOps, ReadOutcome};
use rust_ssh::sftp::client::{SftpBackend, SftpClient};
use rust_ssh::sftp::types::{RemoteEntry, RemoteMeta};

/// In-memory clipboard for App tests.
pub struct FakeClipboard {
    content: Mutex<String>,
    write_error: Mutex<Option<String>>,
    read_outcome: Mutex<Option<ReadOutcome>>,
    pub writes: Mutex<Vec<String>>,
    pub reads: AtomicUsize,
}

impl Default for FakeClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeClipboard {
    pub fn new() -> Self {
        Self {
            content: Mutex::new(String::new()),
            write_error: Mutex::new(None),
            read_outcome: Mutex::new(None),
            writes: Mutex::new(Vec::new()),
            reads: AtomicUsize::new(0),
        }
    }

    pub fn with_text(text: &str) -> Self {
        let clipboard = Self::new();
        *clipboard.content.lock().unwrap() = text.to_string();
        clipboard
    }

    pub fn set_text(&self, text: &str) {
        *self.content.lock().unwrap() = text.to_string();
    }

    pub fn text(&self) -> String {
        self.content.lock().unwrap().clone()
    }

    pub fn set_write_error(&self, error: Option<&str>) {
        *self.write_error.lock().unwrap() = error.map(str::to_string);
    }

    pub fn set_read_outcome(&self, outcome: Option<ReadOutcome>) {
        *self.read_outcome.lock().unwrap() = outcome;
    }

    pub fn arc() -> Arc<Self> {
        Arc::new(Self::new())
    }
}

impl ClipboardOps for FakeClipboard {
    fn write_text(&self, text: &str) -> Result<(), String> {
        self.writes.lock().unwrap().push(text.to_string());
        if let Some(err) = self.write_error.lock().unwrap().clone() {
            return Err(err);
        }
        *self.content.lock().unwrap() = text.to_string();
        Ok(())
    }

    fn read(&self) -> ReadOutcome {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(outcome) = self.read_outcome.lock().unwrap().clone() {
            return outcome;
        }
        let text = self.content.lock().unwrap().clone();
        if text.is_empty() {
            ReadOutcome::Empty
        } else {
            ReadOutcome::Text(text)
        }
    }
}

/// Minimal SFTP backend used when App tests only need a valid SftpClient
/// placeholder (they drive load/command results through AppEvents).
#[derive(Default)]
pub struct DummyInner {
    pub stats: Mutex<HashMap<String, RemoteMeta>>,
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    pub removed: Mutex<Vec<String>>,
    pub renamed: Mutex<Vec<(String, String)>>,
    pub dirs: Mutex<Vec<String>>,
    pub write_opens: AtomicUsize,
}

#[derive(Clone, Default)]
pub struct DummySftp {
    pub inner: Arc<DummyInner>,
}

impl DummySftp {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn client(&self) -> SftpClient {
        SftpClient::new(Arc::new(self.clone()))
    }

    pub fn add_dir(&self, path: &str) {
        self.inner.stats.lock().unwrap().insert(
            path.to_string(),
            RemoteMeta {
                is_dir: true,
                is_file: false,
                is_symlink: false,
                size: 0,
                mode: 0,
                mtime: 0,
            },
        );
    }

    pub fn add_file(&self, path: &str, data: &[u8]) {
        self.inner.stats.lock().unwrap().insert(
            path.to_string(),
            RemoteMeta {
                is_dir: false,
                is_file: true,
                is_symlink: false,
                size: data.len() as u64,
                mode: 0,
                mtime: 0,
            },
        );
        self.inner
            .files
            .lock()
            .unwrap()
            .insert(path.to_string(), data.to_vec());
    }
}

struct Reader {
    data: Vec<u8>,
    pos: usize,
}

impl AsyncRead for Reader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let n = (self.data.len() - self.pos).min(buf.remaining());
        let start = self.pos;
        let chunk = self.data[start..start + n].to_vec();
        buf.put_slice(&chunk);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

struct Writer {
    path: String,
    backend: DummySftp,
    data: Vec<u8>,
}

impl AsyncWrite for Writer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.data.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let data = std::mem::take(&mut self.data);
        self.backend
            .inner
            .files
            .lock()
            .unwrap()
            .insert(self.path.clone(), data);
        Poll::Ready(Ok(()))
    }
}

#[async_trait]
impl SftpBackend for DummySftp {
    async fn realpath(&self, _path: &str) -> Result<String, String> {
        Ok("/home/me".to_string())
    }
    async fn read_dir(&self, _path: &str) -> Result<Vec<RemoteEntry>, String> {
        Ok(Vec::new())
    }
    async fn stat(&self, path: &str) -> Result<RemoteMeta, String> {
        self.inner
            .stats
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))
    }
    async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.inner.dirs.lock().unwrap().push(path.to_string());
        Ok(())
    }
    async fn rmdir(&self, path: &str) -> Result<(), String> {
        self.inner
            .removed
            .lock()
            .unwrap()
            .push(format!("rmdir:{path}"));
        Ok(())
    }
    async fn unlink(&self, path: &str) -> Result<(), String> {
        self.inner.removed.lock().unwrap().push(path.to_string());
        self.inner.files.lock().unwrap().remove(path);
        Ok(())
    }
    async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.inner
            .renamed
            .lock()
            .unwrap()
            .push((old_path.to_string(), new_path.to_string()));
        Ok(())
    }
    async fn open_read(&self, path: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, String> {
        let data = self
            .inner
            .files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))?;
        Ok(Box::new(Reader { data, pos: 0 }))
    }
    async fn open_write(&self, path: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>, String> {
        self.inner.write_opens.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Writer {
            path: path.to_string(),
            backend: self.clone(),
            data: Vec::new(),
        }))
    }
    async fn close(&self) {}
}
