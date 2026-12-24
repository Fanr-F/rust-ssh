//! Real SSH/SFTP connectivity built on `russh` + `russh-sftp`.
//!
//! Terminal sessions run as a background task owning the russh `Handle` and
//! shell channel. The UI communicates with it through `SshHandle` (input /
//! resize / close) and receives `SshEvent`s from the paired receiver.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use russh::client::{self, Handle};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::AgentIdentity;
use russh::keys::{decode_secret_key, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::auth::{AgentTarget, AuthMethod, ConnectPlan, DISCONNECT_TIMEOUT};
use super::known_hosts::{HostKeyVerification, KnownHostsStore};
use super::types::{SshError, SshErrorKind};
use crate::logging::{log_debug, log_info, log_warn};
use crate::sftp::client::{SftpBackend, SftpClient};
use crate::sftp::types::{RemoteEntry, RemoteMeta};

const SHELL_TERM: &str = "xterm-256color";

// ---------------------------------------------------------------------------
// Host key handler + authentication
// ---------------------------------------------------------------------------

struct SessionHandler {
    known_hosts: Arc<KnownHostsStore>,
    host: String,
    port: u16,
    failure: Arc<Mutex<Option<String>>>,
}

impl client::Handler for SessionHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_public_key.public_key();
        let blob = match public_key.to_bytes() {
            Ok(blob) => blob,
            Err(err) => {
                *self.failure.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("Could not encode server host key: {err}"));
                return Ok(false);
            }
        };
        let verification = self.known_hosts.verify(&self.host, self.port, &blob);
        match verification {
            HostKeyVerification::Trusted { fingerprint } => {
                log_debug(
                    "ssh",
                    &format!(
                        "Host key verified for {}:{}: {fingerprint}",
                        self.host, self.port
                    ),
                );
                Ok(true)
            }
            HostKeyVerification::New { fingerprint } => {
                log_warn(
                    "ssh",
                    &format!(
                        "Pinned new host key for {}:{}: {fingerprint}",
                        self.host, self.port
                    ),
                );
                Ok(true)
            }
            HostKeyVerification::Mismatch { message, .. }
            | HostKeyVerification::Error { message, .. } => {
                log_warn("ssh", &message);
                *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                Ok(false)
            }
        }
    }
}

async fn authenticate_with_agent<S>(
    handle: &mut Handle<SessionHandler>,
    username: &str,
    agent: &mut AgentClient<S>,
) -> Result<bool, SshError>
where
    S: AgentStream + Send + Unpin,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| SshError::authentication(format!("ssh-agent request failed: {e}")))?;
    for identity in identities {
        let key = match identity {
            AgentIdentity::PublicKey { key, .. } => key,
            AgentIdentity::Certificate { certificate, .. } => {
                russh::keys::PublicKey::new(certificate.public_key().clone(), "")
            }
        };
        match handle
            .authenticate_publickey_with(username.to_string(), key, None, agent)
            .await
        {
            Ok(result) if result.success() => return Ok(true),
            Ok(_) => continue,
            Err(err) => {
                return Err(SshError::authentication(format!(
                    "ssh-agent authentication failed: {err}"
                )));
            }
        }
    }
    Ok(false)
}

#[cfg(unix)]
async fn authenticate_agent(
    handle: &mut Handle<SessionHandler>,
    username: &str,
    target: &AgentTarget,
) -> Result<bool, SshError> {
    match target {
        AgentTarget::UnixSocket(path) => {
            let mut agent = AgentClient::connect_uds(path).await.map_err(|e| {
                SshError::authentication(format!("Could not connect to ssh-agent at {path}: {e}"))
            })?;
            authenticate_with_agent(handle, username, &mut agent).await
        }
        AgentTarget::WindowsPipe => Err(SshError::authentication(
            "Windows OpenSSH agent is not available on this platform",
        )),
    }
}

#[cfg(windows)]
async fn authenticate_agent(
    handle: &mut Handle<SessionHandler>,
    username: &str,
    target: &AgentTarget,
) -> Result<bool, SshError> {
    match target {
        AgentTarget::WindowsPipe => {
            let pipe = r"\\.\pipe\openssh-ssh-agent";
            let mut agent = AgentClient::connect_named_pipe(pipe).await.map_err(|e| {
                SshError::authentication(format!(
                    "Could not connect to Windows OpenSSH agent at {pipe}: {e}"
                ))
            })?;
            authenticate_with_agent(handle, username, &mut agent).await
        }
        AgentTarget::UnixSocket(_) => Err(SshError::authentication(
            "Unix ssh-agent sockets are not supported on Windows",
        )),
    }
}

#[cfg(not(any(unix, windows)))]
async fn authenticate_agent(
    _handle: &mut Handle<SessionHandler>,
    _username: &str,
    _target: &AgentTarget,
) -> Result<bool, SshError> {
    Err(SshError::authentication(
        "ssh-agent is not supported on this platform",
    ))
}

async fn authenticate(
    handle: &mut Handle<SessionHandler>,
    plan: &ConnectPlan,
) -> Result<bool, SshError> {
    match &plan.method {
        AuthMethod::Password { password } => {
            let Some(password) = password.as_deref().filter(|p| !p.is_empty()) else {
                return Err(SshError::authentication(
                    "No password is available for authentication",
                ));
            };
            let result = handle
                .authenticate_password(plan.username.clone(), password.to_string())
                .await
                .map_err(|e| SshError::authentication(format!("Authentication failed: {e}")))?;
            Ok(result.success())
        }
        AuthMethod::Key {
            key_path,
            bytes,
            passphrase,
            ..
        } => {
            let text = String::from_utf8_lossy(bytes);
            let key = decode_secret_key(&text, passphrase.as_deref()).map_err(|e| {
                SshError::authentication(format!("Could not parse private key at {key_path}: {e}"))
            })?;
            let hash_alg = handle
                .best_supported_rsa_hash()
                .await
                .map_err(|e| SshError::authentication(format!("SSH negotiation failed: {e}")))?
                .flatten();
            let result = handle
                .authenticate_publickey(
                    plan.username.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
                )
                .await
                .map_err(|e| SshError::authentication(format!("Authentication failed: {e}")))?;
            Ok(result.success())
        }
        AuthMethod::Agent { target } => authenticate_agent(handle, &plan.username, target).await,
    }
}

async fn connect_authenticated(
    plan: &ConnectPlan,
    known_hosts: Arc<KnownHostsStore>,
) -> Result<Handle<SessionHandler>, SshError> {
    let failure = Arc::new(Mutex::new(None));
    let handler = SessionHandler {
        known_hosts,
        host: plan.host.clone(),
        port: plan.port,
        failure: failure.clone(),
    };

    let mut config = client::Config::default();
    config.inactivity_timeout = None;
    let config = Arc::new(config);

    let connect_future = async {
        log_info(
            "ssh",
            &format!(
                "Connecting to SSH server host={} port={} username={}",
                plan.host, plan.port, plan.username
            ),
        );
        let mut handle = match client::connect(config, (plan.host.as_str(), plan.port), handler)
            .await
        {
            Ok(handle) => handle,
            Err(err) => {
                if let Some(message) = failure.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    return Err(SshError::host_key(message));
                }
                return Err(SshError::other(format!("Connection failed: {err}")));
            }
        };

        match authenticate(&mut handle, plan).await {
            Ok(true) => Ok(handle),
            Ok(false) => {
                let _ = handle
                    .disconnect(Disconnect::ByApplication, "authentication failed", "en")
                    .await;
                Err(SshError::authentication(format!(
                    "Authentication failed for {}@{}",
                    plan.username, plan.host
                )))
            }
            Err(err) => {
                let _ = handle
                    .disconnect(Disconnect::ByApplication, "authentication failed", "en")
                    .await;
                Err(err)
            }
        }
    };

    match tokio::time::timeout(plan.ready_timeout, connect_future).await {
        Ok(result) => result,
        Err(_) => Err(SshError::timeout(format!(
            "Timed out while connecting to {}:{}",
            plan.host, plan.port
        ))),
    }
}

// ---------------------------------------------------------------------------
// SFTP backend over russh-sftp
// ---------------------------------------------------------------------------

pub struct RusshSftpBackend {
    session: Arc<SftpSession>,
    handle: Handle<SessionHandler>,
}

fn metadata_to_remote_meta(meta: &russh_sftp::client::fs::Metadata) -> RemoteMeta {
    RemoteMeta {
        is_dir: meta.is_dir(),
        is_file: meta.is_regular(),
        is_symlink: meta.is_symlink(),
        size: meta.size.unwrap_or(0),
        mode: meta.permissions.unwrap_or(0),
        mtime: meta.mtime.map(i64::from).unwrap_or(0),
    }
}

#[async_trait]
impl SftpBackend for RusshSftpBackend {
    async fn realpath(&self, path: &str) -> Result<String, String> {
        self.session
            .canonicalize(path)
            .await
            .map(|s| s.to_string())
            .map_err(|e| e.to_string())
    }

    async fn read_dir(&self, path: &str) -> Result<Vec<RemoteEntry>, String> {
        let entries = self
            .session
            .read_dir(path)
            .await
            .map_err(|e| e.to_string())?;
        Ok(entries
            .map(|entry| {
                let meta = entry.metadata();
                RemoteEntry {
                    name: entry.file_name().to_string(),
                    is_dir: meta.is_dir(),
                    is_file: meta.is_regular(),
                    is_symlink: meta.is_symlink(),
                    size: meta.size.unwrap_or(0),
                    mode: meta.permissions.unwrap_or(0),
                    mtime: meta.mtime.map(i64::from).unwrap_or(0),
                    longname: String::new(),
                }
            })
            .collect())
    }

    async fn stat(&self, path: &str) -> Result<RemoteMeta, String> {
        self.session
            .metadata(path)
            .await
            .map(|meta| metadata_to_remote_meta(&meta))
            .map_err(|e| e.to_string())
    }

    async fn mkdir(&self, path: &str) -> Result<(), String> {
        self.session
            .create_dir(path)
            .await
            .map_err(|e| e.to_string())
    }

    async fn rmdir(&self, path: &str) -> Result<(), String> {
        self.session
            .remove_dir(path)
            .await
            .map_err(|e| e.to_string())
    }

    async fn unlink(&self, path: &str) -> Result<(), String> {
        self.session
            .remove_file(path)
            .await
            .map_err(|e| e.to_string())
    }

    async fn rename(&self, old_path: &str, new_path: &str) -> Result<(), String> {
        self.session
            .rename(old_path, new_path)
            .await
            .map_err(|e| e.to_string())
    }

    async fn open_read(&self, path: &str) -> Result<Box<dyn AsyncRead + Unpin + Send>, String> {
        let file = self.session.open(path).await.map_err(|e| e.to_string())?;
        Ok(Box::new(file))
    }

    async fn open_write(&self, path: &str) -> Result<Box<dyn AsyncWrite + Unpin + Send>, String> {
        let file = self.session.create(path).await.map_err(|e| e.to_string())?;
        Ok(Box::new(file))
    }

    async fn close(&self) {
        let _ = self.session.close().await;
        let _ = tokio::time::timeout(
            DISCONNECT_TIMEOUT,
            self.handle.disconnect(Disconnect::ByApplication, "", "en"),
        )
        .await;
    }
}

/// Connect a new, independent SSH connection and open its SFTP subsystem.
pub async fn connect_sftp_client(
    plan: &ConnectPlan,
    known_hosts: Arc<KnownHostsStore>,
) -> Result<SftpClient, SshError> {
    let handle = connect_authenticated(plan, known_hosts).await?;
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| SshError::other(format!("Could not open SFTP session channel: {e}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| SshError::other(format!("Could not request SFTP subsystem: {e}")))?;

    // Wait for the subsystem request reply before starting the SFTP protocol.
    let accepted = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return Ok(()),
                Some(ChannelMsg::Failure) => {
                    return Err(SshError::other(
                        "Server rejected the SFTP subsystem request",
                    ));
                }
                Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => {
                    return Err(SshError::other(
                        "SFTP channel closed before subsystem start",
                    ));
                }
                Some(_) => {}
            }
        }
    })
    .await;
    match accepted {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return Err(err);
        }
        Err(_) => {
            let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
            return Err(SshError::timeout(
                "Timed out waiting for the SFTP subsystem",
            ));
        }
    }

    let stream = channel.into_stream();
    let session = SftpSession::new(stream)
        .await
        .map_err(|e| SshError::other(format!("SFTP initialization failed: {e}")))?;
    let backend = RusshSftpBackend {
        session: Arc::new(session),
        handle,
    };
    Ok(SftpClient::new(Arc::new(backend)))
}

// ---------------------------------------------------------------------------
// Terminal session task
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshCommand {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshEvent {
    Connected,
    ShellReady,
    Data(Vec<u8>),
    Error { kind: SshErrorKind, message: String },
    ShellClosed,
    Closed,
}

/// Sender side handle stored by a terminal tab.
#[derive(Clone)]
pub struct SshHandle {
    tx: mpsc::UnboundedSender<SshCommand>,
    closed: CancellationToken,
}

impl SshHandle {
    pub fn from_parts(tx: mpsc::UnboundedSender<SshCommand>, closed: CancellationToken) -> Self {
        Self { tx, closed }
    }

    pub fn send_input(&self, data: Vec<u8>) -> bool {
        if data.is_empty() {
            return true;
        }
        self.tx.send(SshCommand::Input(data)).is_ok()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> bool {
        self.tx
            .send(SshCommand::Resize {
                cols: u32::from(cols.max(1)),
                rows: u32::from(rows.max(1)),
            })
            .is_ok()
    }

    pub fn close(&self) {
        let _ = self.tx.send(SshCommand::Close);
    }

    pub async fn disconnect(&self, timeout: Duration) {
        self.close();
        let _ = tokio::time::timeout(timeout, self.closed.cancelled()).await;
    }

    pub fn is_closed(&self) -> bool {
        self.closed.is_cancelled()
    }
}

/// Spawn a terminal SSH session. Returns the control handle and an event
/// receiver. Connection, PTY and shell requests happen inside the task.
pub fn spawn_terminal_session(
    plan: ConnectPlan,
    known_hosts: Arc<KnownHostsStore>,
    cols: u16,
    rows: u16,
) -> (SshHandle, mpsc::UnboundedReceiver<SshEvent>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let closed = CancellationToken::new();
    let handle = SshHandle::from_parts(cmd_tx, closed.clone());

    tokio::spawn(async move {
        run_terminal_session(plan, known_hosts, cols, rows, cmd_rx, event_tx.clone()).await;
        let _ = event_tx.send(SshEvent::Closed);
        closed.cancel();
    });

    (handle, event_rx)
}

async fn disconnect_quietly(handle: &Handle<SessionHandler>) {
    let _ = tokio::time::timeout(
        DISCONNECT_TIMEOUT,
        handle.disconnect(Disconnect::ByApplication, "", "en"),
    )
    .await;
}

async fn run_terminal_session(
    plan: ConnectPlan,
    known_hosts: Arc<KnownHostsStore>,
    cols: u16,
    rows: u16,
    mut cmd_rx: mpsc::UnboundedReceiver<SshCommand>,
    event_tx: mpsc::UnboundedSender<SshEvent>,
) {
    let handle = match connect_authenticated(&plan, known_hosts).await {
        Ok(handle) => handle,
        Err(err) => {
            let _ = event_tx.send(SshEvent::Error {
                kind: err.kind,
                message: err.message,
            });
            return;
        }
    };
    log_info("ssh", "SSH connection ready");
    let _ = event_tx.send(SshEvent::Connected);

    let mut channel = match handle.channel_open_session().await {
        Ok(channel) => channel,
        Err(err) => {
            let _ = event_tx.send(SshEvent::Error {
                kind: SshErrorKind::Other,
                message: format!("Could not open shell channel: {err}"),
            });
            disconnect_quietly(&handle).await;
            return;
        }
    };
    if let Err(err) = channel
        .request_pty(
            true,
            SHELL_TERM,
            u32::from(cols),
            u32::from(rows),
            0,
            0,
            &[],
        )
        .await
    {
        let _ = event_tx.send(SshEvent::Error {
            kind: SshErrorKind::Other,
            message: format!("Could not request PTY: {err}"),
        });
        disconnect_quietly(&handle).await;
        return;
    }
    if let Err(err) = channel.request_shell(true).await {
        let _ = event_tx.send(SshEvent::Error {
            kind: SshErrorKind::Other,
            message: format!("Could not start shell: {err}"),
        });
        disconnect_quietly(&handle).await;
        return;
    }

    // Wait for the shell request to be accepted. Early data (if any) is
    // forwarded and terminal/window replies are ignored.
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => break,
            Some(ChannelMsg::Failure) => {
                let _ = event_tx.send(SshEvent::Error {
                    kind: SshErrorKind::Other,
                    message: "Server rejected the shell request".to_string(),
                });
                disconnect_quietly(&handle).await;
                return;
            }
            Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                let _ = event_tx.send(SshEvent::Data(data.to_vec()));
            }
            Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => {
                let _ = event_tx.send(SshEvent::ShellClosed);
                disconnect_quietly(&handle).await;
                return;
            }
            Some(_) => {}
        }
    }
    let _ = event_tx.send(SshEvent::ShellReady);

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SshCommand::Input(data)) => {
                        log_debug("ssh", &format!("[OUT] ({}B)", data.len()));
                        if let Err(err) = channel.data_bytes(data).await {
                            let _ = event_tx.send(SshEvent::Error {
                                kind: SshErrorKind::Other,
                                message: format!("Failed to write to shell: {err}"),
                            });
                            break;
                        }
                    }
                    Some(SshCommand::Resize { cols, rows }) => {
                        log_debug("ssh", &format!("[RESIZE] cols={cols} rows={rows}"));
                        if let Err(err) = channel.window_change(cols, rows, 0, 0).await {
                            log_debug("ssh", &format!("window_change failed: {err}"));
                        }
                    }
                    Some(SshCommand::Close) | None => break,
                }
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let _ = event_tx.send(SshEvent::Data(data.to_vec()));
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        let _ = event_tx.send(SshEvent::ShellClosed);
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
    }

    disconnect_quietly(&handle).await;
}
