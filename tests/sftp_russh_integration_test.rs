//! End-to-end SFTP test against an in-process `russh` server exposing a real
//! `russh_sftp` subsystem backed by a temporary directory.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode, Version,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use rust_ssh::sftp::paths::normalize_posix;
use rust_ssh::ssh::auth::{build_connect_config, AuthOptions};
use rust_ssh::ssh::connection::connect_sftp_client;
use rust_ssh::ssh::known_hosts::KnownHostsStore;
use rust_ssh::types::{AuthType, ConnectionConfig};

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

fn err_code(err: &std::io::Error) -> StatusCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn attrs_from(meta: &fs::Metadata, symlink: bool) -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    if symlink {
        attrs.set_symlink(true);
    } else if meta.is_dir() {
        attrs.set_dir(true);
    } else {
        attrs.set_regular(true);
    }
    #[cfg(unix)]
    let perm_bits = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o7777
    };
    #[cfg(not(unix))]
    let perm_bits = if meta.is_dir() { 0o755 } else { 0o644 };
    attrs.permissions = Some(attrs.permissions.unwrap_or(0) | perm_bits);
    attrs.size = Some(meta.len());
    attrs.uid = Some(0);
    attrs.gid = Some(0);
    attrs.mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32);
    attrs
}

enum OpenHandle {
    File(fs::File),
    Dir {
        entries: Vec<(String, FileAttributes)>,
        sent: bool,
    },
}

struct SftpSession {
    root: PathBuf,
    handles: HashMap<Vec<u8>, OpenHandle>,
    next_id: u64,
}

impl SftpSession {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            handles: HashMap::new(),
            next_id: 1,
        }
    }

    fn local(&self, remote: &str) -> PathBuf {
        let normalized = if remote.is_empty() || remote == "." {
            "/".to_string()
        } else {
            normalize_posix(remote)
        };
        let rel = normalized.trim_start_matches('/');
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    fn insert(&mut self, handle: OpenHandle) -> SftpHandle {
        let key = format!("h{}", self.next_id).into_bytes();
        self.next_id += 1;
        self.handles.insert(key.clone(), handle);
        SftpHandle::from(key)
    }
}

impl russh_sftp::server::Handler for SftpSession {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let text = path.to_string();
        let remote = if text == "." || text.is_empty() {
            "/".to_string()
        } else if text.starts_with('/') {
            normalize_posix(&text)
        } else {
            normalize_posix(&format!("/{text}"))
        };
        Ok(Name {
            id,
            files: vec![File {
                filename: remote,
                longname: String::new(),
                attrs: FileAttributes::dummy(),
            }],
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let meta = fs::metadata(self.local(&path.to_string())).map_err(|e| err_code(&e))?;
        Ok(Attrs {
            id,
            attrs: attrs_from(&meta, false),
        })
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let meta = fs::symlink_metadata(self.local(&path.to_string())).map_err(|e| err_code(&e))?;
        let symlink = meta.file_type().is_symlink();
        Ok(Attrs {
            id,
            attrs: attrs_from(&meta, symlink),
        })
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let dir = self.local(&path.to_string());
        let mut entries = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| err_code(&e))? {
            let entry = entry.map_err(|e| err_code(&e))?;
            let name = entry.file_name().to_string_lossy().to_string();
            let meta = fs::symlink_metadata(entry.path()).map_err(|e| err_code(&e))?;
            let symlink = meta.file_type().is_symlink();
            entries.push((name, attrs_from(&meta, symlink)));
        }
        let handle = self.insert(OpenHandle::Dir {
            entries,
            sent: false,
        });
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        let Some(OpenHandle::Dir { entries, sent }) = self.handles.get_mut(handle.as_bytes())
        else {
            return Err(StatusCode::Failure);
        };
        if *sent {
            return Err(StatusCode::Eof);
        }
        *sent = true;
        let files = entries
            .iter()
            .map(|(name, attrs)| File {
                filename: name.clone(),
                longname: String::new(),
                attrs: attrs.clone(),
            })
            .collect();
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = self.local(&filename.to_string());
        let options: OpenOptions = pflags.into();
        let file = options.open(path).map_err(|e| err_code(&e))?;
        let handle = self.insert(OpenHandle::File(file));
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(OpenHandle::File(file)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| err_code(&e))?;
        let mut buffer = vec![0u8; len as usize];
        let read = file.read(&mut buffer).map_err(|e| err_code(&e))?;
        if read == 0 {
            return Err(StatusCode::Eof);
        }
        buffer.truncate(read);
        Ok(Data { id, data: buffer })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(OpenHandle::File(file)) = self.handles.get_mut(handle.as_bytes()) else {
            return Err(StatusCode::Failure);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| err_code(&e))?;
        file.write_all(&data).map_err(|e| err_code(&e))?;
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(handle.as_bytes());
        Ok(ok_status(id))
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        fs::remove_file(self.local(&filename.to_string())).map_err(|e| err_code(&e))?;
        Ok(ok_status(id))
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        fs::create_dir(self.local(&path.to_string())).map_err(|e| err_code(&e))?;
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        fs::remove_dir(self.local(&path.to_string())).map_err(|e| err_code(&e))?;
        Ok(ok_status(id))
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> Result<Status, Self::Error> {
        fs::rename(
            self.local(&oldpath.to_string()),
            self.local(&newpath.to_string()),
        )
        .map_err(|e| err_code(&e))?;
        Ok(ok_status(id))
    }
}

#[derive(Clone)]
struct TestServer {
    root: PathBuf,
}

struct SshSession {
    root: PathBuf,
    channels: Arc<tokio::sync::Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl server::Server for TestServer {
    type Handler = SshSession;
    fn new_client(&mut self, _: Option<SocketAddr>) -> SshSession {
        SshSession {
            root: self.root.clone(),
            channels: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }
}

impl server::Handler for SshSession {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == "tester" && password == "secret" {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        let channel = self.channels.lock().await.remove(&channel_id);
        let Some(channel) = channel else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        session.channel_success(channel_id)?;
        let handler = SftpSession::new(self.root.clone());
        russh_sftp::server::run(channel.into_stream(), handler).await;
        Ok(())
    }
}

async fn start_sftp_server(root: PathBuf) -> SocketAddr {
    let mut config = server::Config::default();
    config.inactivity_timeout = Some(Duration::from_secs(30));
    config.auth_rejection_time = Duration::from_millis(10);
    config.auth_rejection_time_initial = Some(Duration::from_millis(0));
    let mut rng = rand::rng();
    config.keys = vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()];
    let config = Arc::new(config);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut server = TestServer { root };
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let handler = server.new_client(None);
            let config = config.clone();
            tokio::spawn(async move {
                let _ = server::run_stream(config, socket, handler).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn russh_sftp_backend_browses_uploads_downloads_and_mutates_real_subsystem() {
    let server_root = tempfile::tempdir().unwrap();
    fs::write(server_root.path().join("hello.txt"), b"hello sftp").unwrap();
    fs::create_dir(server_root.path().join("sub")).unwrap();
    let addr = start_sftp_server(server_root.path().to_path_buf()).await;

    let client_work = tempfile::tempdir().unwrap();
    let mut connection = ConnectionConfig::new(
        "c1",
        "SFTP Test",
        "127.0.0.1",
        addr.port(),
        "tester",
        AuthType::Password,
    );
    connection.password = Some("secret".to_string());
    let plan = build_connect_config(
        &connection,
        &AuthOptions::new(client_work.path(), HashMap::new()),
    )
    .unwrap();
    let known_hosts = Arc::new(KnownHostsStore::new(
        client_work.path().join("known_hosts.json"),
    ));
    let client = connect_sftp_client(&plan, known_hosts)
        .await
        .expect("connect + sftp subsystem");

    // realpath / readdir / stat.
    assert_eq!(client.realpath(".").await.unwrap(), "/");
    let mut entries = client.readdir("/").await.unwrap();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["hello.txt", "sub"]);
    let hello = entries.iter().find(|e| e.name == "hello.txt").unwrap();
    assert!(hello.is_file);
    assert!(!hello.is_directory);
    assert_eq!(hello.size, 10);
    assert!(hello.mtime > 0);
    let sub = entries.iter().find(|e| e.name == "sub").unwrap();
    assert!(sub.is_directory);
    assert!(client.readdir("/sub").await.unwrap().is_empty());

    // mkdir.
    client.mkdir("/newdir").await.unwrap();
    assert!(server_root.path().join("newdir").is_dir());
    assert!(client
        .readdir("/")
        .await
        .unwrap()
        .iter()
        .any(|e| e.name == "newdir" && e.is_directory));

    // Upload with progress.
    let local_upload = client_work.path().join("upload.txt");
    let upload_data: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
    fs::write(&local_upload, &upload_data).unwrap();
    let cancel = CancellationToken::new();
    let last_progress = std::sync::Mutex::new((0u64, 0u64));
    client
        .upload(
            &local_upload,
            "/newdir/uploaded.txt",
            &cancel,
            &|transferred, total| {
                *last_progress.lock().unwrap() = (transferred, total);
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read(server_root.path().join("newdir").join("uploaded.txt")).unwrap(),
        upload_data
    );
    assert_eq!(
        *last_progress.lock().unwrap(),
        (upload_data.len() as u64, upload_data.len() as u64)
    );

    // Download with progress.
    let local_download = client_work.path().join("downloaded.txt");
    let progress = std::sync::Mutex::new((0u64, 0u64));
    client
        .download(
            "/newdir/uploaded.txt",
            &local_download,
            &cancel,
            &|transferred, total| {
                *progress.lock().unwrap() = (transferred, total);
            },
        )
        .await
        .unwrap();
    assert_eq!(fs::read(&local_download).unwrap(), upload_data);
    assert_eq!(
        *progress.lock().unwrap(),
        (upload_data.len() as u64, upload_data.len() as u64)
    );

    // Rename, unlink, rmdir.
    client
        .rename("/newdir/uploaded.txt", "/newdir/renamed.txt")
        .await
        .unwrap();
    assert!(server_root
        .path()
        .join("newdir")
        .join("renamed.txt")
        .is_file());
    client.unlink("/newdir/renamed.txt").await.unwrap();
    assert!(!server_root
        .path()
        .join("newdir")
        .join("renamed.txt")
        .exists());
    client.rmdir("/newdir").await.unwrap();
    assert!(!server_root.path().join("newdir").exists());

    // Failed operations surface backend errors as strings.
    assert!(client.stat("/missing").await.is_err());
    assert!(client.unlink("/missing").await.is_err());

    client.close().await;
}
