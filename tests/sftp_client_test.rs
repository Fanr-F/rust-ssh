use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

use rust_ssh::sftp::client::{is_transfer_cancelled, SftpBackend, SftpClient, TransferError};
use rust_ssh::sftp::types::{RemoteEntry, RemoteMeta};

struct FakeReader {
    data: Vec<u8>,
    pos: usize,
}

impl AsyncRead for FakeReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let remaining = self.data.len().saturating_sub(self.pos);
        let n = remaining.min(buf.remaining());
        let start = self.pos;
        let chunk = self.data[start..start + n].to_vec();
        buf.put_slice(&chunk);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

struct FakeWriter {
    path: String,
    backend: FakeBackend,
    data: Vec<u8>,
    fail_error: Option<String>,
    committed: bool,
}

impl AsyncWrite for FakeWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(err) = &self.fail_error {
            return Poll::Ready(Err(io::Error::other(err.clone())));
        }
        self.data.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.fail_error.is_none() && !self.committed {
            self.committed = true;
            let data = std::mem::take(&mut self.data);
            self.backend
                .files
                .lock()
                .unwrap()
                .insert(self.path.clone(), data);
        }
        Poll::Ready(Ok(()))
    }
}

struct FakeData {
    entries: Vec<RemoteEntry>,
    stats: HashMap<String, RemoteMeta>,
    realpath: Option<String>,
}

struct FakeInner {
    data: Mutex<FakeData>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    removed: Mutex<Vec<String>>,
    directories: Mutex<Vec<String>>,
    renamed: Mutex<Vec<(String, String)>>,
    write_error: Mutex<Option<String>>,
    write_opens: AtomicUsize,
}

#[derive(Clone)]
struct FakeBackend {
    inner: Arc<FakeInner>,
}

impl std::ops::Deref for FakeBackend {
    type Target = FakeInner;
    fn deref(&self) -> &FakeInner {
        &self.inner
    }
}

impl FakeBackend {
    fn new(entries: Vec<RemoteEntry>, stats: HashMap<String, RemoteMeta>) -> Self {
        Self {
            inner: Arc::new(FakeInner {
                data: Mutex::new(FakeData {
                    entries,
                    stats,
                    realpath: Some("/remote".to_string()),
                }),
                files: Mutex::new(HashMap::new()),
                removed: Mutex::new(Vec::new()),
                directories: Mutex::new(Vec::new()),
                renamed: Mutex::new(Vec::new()),
                write_error: Mutex::new(None),
                write_opens: AtomicUsize::new(0),
            }),
        }
    }

    fn client(&self) -> SftpClient {
        SftpClient::new(Arc::new(self.clone()))
    }
}

fn entry(name: &str, is_dir: bool, is_file: bool, is_symlink: bool, size: u64) -> RemoteEntry {
    RemoteEntry {
        name: name.to_string(),
        is_dir,
        is_file,
        is_symlink,
        size,
        mode: 0,
        mtime: 0,
        longname: name.to_string(),
    }
}

fn meta(is_dir: bool, is_file: bool, size: u64) -> RemoteMeta {
    RemoteMeta {
        is_dir,
        is_file,
        is_symlink: false,
        size,
        mode: 0,
        mtime: 0,
    }
}

#[async_trait]
impl SftpBackend for FakeBackend {
    async fn realpath(&self, _path: &str) -> Result<String, String> {
        self.data
            .lock()
            .unwrap()
            .realpath
            .clone()
            .ok_or_else(|| "realpath failed".to_string())
    }

    async fn read_dir(&self, _path: &str) -> Result<Vec<RemoteEntry>, String> {
        Ok(self.data.lock().unwrap().entries.clone())
    }

    async fn stat(&self, path: &str) -> Result<RemoteMeta, String> {
        self.data
            .lock()
            .unwrap()
            .stats
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))
    }

    async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.directories.lock().unwrap().push(path.to_string());
        Ok(())
    }

    async fn rmdir(&self, path: &str) -> Result<(), String> {
        self.removed.lock().unwrap().push(format!("rmdir:{path}"));
        Ok(())
    }

    async fn unlink(&self, path: &str) -> Result<(), String> {
        self.removed.lock().unwrap().push(path.to_string());
        self.files.lock().unwrap().remove(path);
        Ok(())
    }

    async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.renamed
            .lock()
            .unwrap()
            .push((old_path.to_string(), new_path.to_string()));
        Ok(())
    }

    async fn open_read(&self, path: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, String> {
        let data = self
            .files
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .ok_or_else(|| format!("ENOENT: {path}"))?;
        Ok(Box::new(FakeReader { data, pos: 0 }))
    }

    async fn open_write(&self, path: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>, String> {
        self.write_opens.fetch_add(1, Ordering::SeqCst);
        let fail_error = self.write_error.lock().unwrap().clone();
        Ok(Box::new(FakeWriter {
            path: path.to_string(),
            backend: self.clone(),
            data: Vec::new(),
            fail_error,
            committed: false,
        }))
    }

    async fn close(&self) {}
}

#[tokio::test]
async fn readdir_resolves_symlinks_filters_dots_and_sorts() {
    let mut stats = HashMap::new();
    stats.insert("/home/me/link".to_string(), meta(true, false, 0));
    stats.insert("/home/me/z-dir-link".to_string(), meta(true, false, 0));
    let backend = FakeBackend::new(
        vec![
            entry(".", true, false, false, 0),
            entry("..", true, false, false, 0),
            entry("plain.txt", false, true, false, 3),
            entry("a.txt", false, true, false, 3),
            entry("link", false, false, true, 7),
            entry("z-dir-link", false, false, true, 0),
            entry("broken", false, false, true, 11),
        ],
        stats,
    );
    let client = backend.client();
    let items = client.readdir("/home/me").await.unwrap();
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["link", "z-dir-link", "a.txt", "broken", "plain.txt"]
    );

    let link = items.iter().find(|i| i.name == "link").unwrap();
    assert!(link.is_symlink);
    assert!(link.is_directory);
    assert!(!link.is_file);

    let dir_link = items.iter().find(|i| i.name == "z-dir-link").unwrap();
    assert!(dir_link.is_symlink && dir_link.is_directory);

    let broken = items.iter().find(|i| i.name == "broken").unwrap();
    assert!(broken.is_symlink);
    assert!(!broken.is_directory);
    assert_eq!(broken.size, 11);

    let plain = items.iter().find(|i| i.name == "plain.txt").unwrap();
    assert!(plain.is_file);
    assert_eq!(plain.size, 3);
}

#[tokio::test]
async fn upload_copies_file_commits_and_reports_progress() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("a.txt");
    std::fs::write(&local, "hello remote").unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let progress = Mutex::new(Vec::<(u64, u64)>::new());
    let on_progress = |t: u64, total: u64| progress.lock().unwrap().push((t, total));

    client
        .upload(&local, "/remote/a.txt", &cancel, &on_progress)
        .await
        .unwrap();
    assert_eq!(
        backend
            .files
            .lock()
            .unwrap()
            .get("/remote/a.txt")
            .map(Vec::as_slice),
        Some(b"hello remote".as_slice())
    );
    assert_eq!(progress.lock().unwrap().last().copied(), Some((12, 12)));
}

#[tokio::test]
async fn upload_empty_file_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("empty.bin");
    std::fs::write(&local, b"").unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let progress = Mutex::new(Vec::<(u64, u64)>::new());
    let on_progress = |t: u64, total: u64| progress.lock().unwrap().push((t, total));

    client
        .upload(&local, "/remote/empty.bin", &cancel, &on_progress)
        .await
        .unwrap();
    assert_eq!(
        backend
            .files
            .lock()
            .unwrap()
            .get("/remote/empty.bin")
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(progress.lock().unwrap().last().copied(), Some((0, 0)));
}

#[tokio::test]
async fn upload_large_file_streams_multiple_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("big.bin");
    let data: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&local, &data).unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let chunks = AtomicUsize::new(0);
    let on_progress = |_t: u64, _total: u64| {
        chunks.fetch_add(1, Ordering::SeqCst);
    };

    client
        .upload(&local, "/remote/big.bin", &cancel, &on_progress)
        .await
        .unwrap();
    assert_eq!(
        backend.files.lock().unwrap().get("/remote/big.bin"),
        Some(&data)
    );
    assert!(chunks.load(Ordering::SeqCst) >= 4);
}

#[tokio::test]
async fn upload_surfaces_remote_write_error_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("a.txt");
    std::fs::write(&local, "ssh2 upload").unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    *backend.write_error.lock().unwrap() = Some("remote write failed".to_string());
    let client = backend.client();
    let cancel = CancellationToken::new();

    let err = client
        .upload(&local, "/remote/a.txt", &cancel, &|_, _| {})
        .await
        .unwrap_err();
    match err {
        TransferError::Failed(message) => assert_eq!(message, "remote write failed"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(!backend.files.lock().unwrap().contains_key("/remote/a.txt"));
    assert!(backend
        .removed
        .lock()
        .unwrap()
        .contains(&"/remote/a.txt".to_string()));
}

#[tokio::test]
async fn upload_cancellation_removes_partial_remote_file() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("a.txt");
    std::fs::write(&local, "x".repeat(4096)).unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let cancel_in_callback = cancel.clone();

    let err = client
        .upload(&local, "/remote/a.txt", &cancel, &|transferred, _| {
            if transferred > 0 {
                cancel_in_callback.cancel();
            }
        })
        .await
        .unwrap_err();
    assert!(is_transfer_cancelled(&err));
    assert!(backend
        .removed
        .lock()
        .unwrap()
        .contains(&"/remote/a.txt".to_string()));
    assert!(!backend.files.lock().unwrap().contains_key("/remote/a.txt"));
}

#[tokio::test]
async fn upload_with_already_cancelled_signal_never_opens_remote_file() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("a.txt");
    std::fs::write(&local, "abc").unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let err = client
        .upload(&local, "/remote/a.txt", &cancel, &|_, _| {})
        .await
        .unwrap_err();
    assert!(is_transfer_cancelled(&err));
    assert_eq!(backend.write_opens.load(Ordering::SeqCst), 0);
    assert!(backend.removed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn upload_missing_local_file_fails_without_opening_remote() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope.txt");
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let err = client
        .upload(&missing, "/remote/nope.txt", &cancel, &|_, _| {})
        .await
        .unwrap_err();
    assert!(matches!(err, TransferError::Failed(_)));
    assert_eq!(backend.write_opens.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn download_writes_file_locally_and_reports_progress() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("b.txt");
    let mut stats = HashMap::new();
    stats.insert("/remote/b.txt".to_string(), meta(false, true, 4));
    let backend = FakeBackend::new(vec![], stats);
    backend
        .files
        .lock()
        .unwrap()
        .insert("/remote/b.txt".to_string(), b"down".to_vec());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let progress = Mutex::new(Vec::<(u64, u64)>::new());
    let on_progress = |t: u64, total: u64| progress.lock().unwrap().push((t, total));

    client
        .download("/remote/b.txt", &local, &cancel, &on_progress)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&local).unwrap(), "down");
    assert_eq!(progress.lock().unwrap().last().copied(), Some((4, 4)));
}

#[tokio::test]
async fn download_cancellation_removes_partial_local_file() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("b.txt");
    let mut stats = HashMap::new();
    stats.insert("/remote/b.txt".to_string(), meta(false, true, 1024));
    let backend = FakeBackend::new(vec![], stats);
    backend
        .files
        .lock()
        .unwrap()
        .insert("/remote/b.txt".to_string(), vec![1u8; 1024]);
    let client = backend.client();
    let cancel = CancellationToken::new();
    let cancel_in_callback = cancel.clone();

    let err = client
        .download("/remote/b.txt", &local, &cancel, &|transferred, _| {
            if transferred > 0 {
                cancel_in_callback.cancel();
            }
        })
        .await
        .unwrap_err();
    assert!(is_transfer_cancelled(&err));
    assert!(!local.exists());
}

#[tokio::test]
async fn download_with_already_cancelled_signal_creates_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("b.txt");
    let backend = FakeBackend::new(vec![], HashMap::new());
    backend
        .files
        .lock()
        .unwrap()
        .insert("/remote/b.txt".to_string(), b"data".to_vec());
    let client = backend.client();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = client
        .download("/remote/b.txt", &local, &cancel, &|_, _| {})
        .await
        .unwrap_err();
    assert!(is_transfer_cancelled(&err));
    assert!(!local.exists());
}

#[tokio::test]
async fn download_missing_remote_file_or_parent_fails() {
    let dir = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    let cancel = CancellationToken::new();
    let local = dir.path().join("x.bin");
    let err = client
        .download("/remote/missing.bin", &local, &cancel, &|_, _| {})
        .await
        .unwrap_err();
    assert!(matches!(err, TransferError::Failed(_)));
    assert!(!local.exists());

    backend
        .files
        .lock()
        .unwrap()
        .insert("/remote/x.bin".to_string(), b"x".to_vec());
    let nested = dir.path().join("no-such-parent").join("x.bin");
    let err = client
        .download("/remote/x.bin", &nested, &cancel, &|_, _| {})
        .await
        .unwrap_err();
    assert!(matches!(err, TransferError::Failed(_)));
    assert!(!nested.exists());
}

#[tokio::test]
async fn operations_forward_to_backend() {
    let backend = FakeBackend::new(vec![], HashMap::new());
    let client = backend.client();
    assert_eq!(client.realpath(".").await.unwrap(), "/remote");
    client.mkdir("/remote/newdir").await.unwrap();
    assert_eq!(
        backend.directories.lock().unwrap().as_slice(),
        &["/remote/newdir"]
    );
    client.rename("/a", "/b").await.unwrap();
    assert_eq!(
        backend.renamed.lock().unwrap().as_slice(),
        &[("/a".to_string(), "/b".to_string())]
    );
    client.unlink("/remote/file").await.unwrap();
    assert!(backend
        .removed
        .lock()
        .unwrap()
        .contains(&"/remote/file".to_string()));
    client.rmdir("/remote/dir").await.unwrap();
    assert!(backend
        .removed
        .lock()
        .unwrap()
        .contains(&"rmdir:/remote/dir".to_string()));
    client.mkdir("/remote/x").await.unwrap();
    assert_eq!(backend.directories.lock().unwrap().len(), 2);
    client.close().await;
}
