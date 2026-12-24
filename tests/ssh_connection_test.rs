use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::keys::{Algorithm, PrivateKey, PublicKey, PublicKeyOrCertificate};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

use rust_ssh::sftp::types::RemoteEntry;
use rust_ssh::ssh::auth::{build_connect_config, AuthOptions, ConnectPlan};
use rust_ssh::ssh::connection::{spawn_terminal_session, SshCommand, SshEvent, SshHandle};
use rust_ssh::ssh::known_hosts::{known_host_key_id, parse_known_hosts, KnownHostsStore};
use rust_ssh::ssh::types::SshErrorKind;
use rust_ssh::types::{AuthType, ConnectionConfig};

#[derive(Default)]
struct ServerRecords {
    pty: Mutex<Vec<(u32, u32, String)>>,
    windows: Mutex<Vec<(u32, u32)>>,
    data: Mutex<Vec<Vec<u8>>>,
    connections: Mutex<usize>,
}

#[derive(Clone)]
struct TestServer {
    accept_password: Option<(String, String)>,
    accept_key: Option<PublicKey>,
    records: Arc<ServerRecords>,
}

struct TestHandler {
    accept_password: Option<(String, String)>,
    accept_key: Option<PublicKey>,
    records: Arc<ServerRecords>,
}

impl server::Server for TestServer {
    type Handler = TestHandler;
    fn new_client(&mut self, _: Option<SocketAddr>) -> TestHandler {
        *self.records.connections.lock().unwrap() += 1;
        TestHandler {
            accept_password: self.accept_password.clone(),
            accept_key: self.accept_key.clone(),
            records: self.records.clone(),
        }
    }
}

impl server::Handler for TestHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if let Some((expected_user, expected_password)) = &self.accept_password {
            if !expected_user.is_empty() && user != expected_user {
                return Ok(Auth::reject());
            }
            if password == expected_password {
                return Ok(Auth::Accept);
            }
        }
        Ok(Auth::reject())
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if let Some(expected) = &self.accept_key {
            if user == "tester" && key.public_key.key_data() == expected.key_data() {
                return Ok(Auth::Accept);
            }
        }
        Ok(Auth::reject())
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .pty
            .lock()
            .unwrap()
            .push((col_width, row_height, term.to_string()));
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"hello shell\r\n".to_vec())?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records.data.lock().unwrap().push(data.to_vec());
        if data == b"exit\n" {
            session.close(channel)?;
            return Ok(());
        }
        let reply = format!("echo:{}", String::from_utf8_lossy(data)).into_bytes();
        session.data(channel, reply)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        _channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.records
            .windows
            .lock()
            .unwrap()
            .push((col_width, row_height));
        Ok(())
    }
}

struct TestServerHandle {
    addr: SocketAddr,
    records: Arc<ServerRecords>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_server(
    accept_password: Option<(&str, &str)>,
    accept_key: Option<PublicKey>,
) -> TestServerHandle {
    let mut config = server::Config::default();
    config.inactivity_timeout = Some(Duration::from_secs(30));
    config.auth_rejection_time = Duration::from_millis(10);
    config.auth_rejection_time_initial = Some(Duration::from_millis(0));
    let mut rng = rand::rng();
    let host_key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    config.keys = vec![host_key];
    let config = Arc::new(config);

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let records = Arc::new(ServerRecords::default());
    let mut server = TestServer {
        accept_password: accept_password.map(|(u, p)| (u.to_string(), p.to_string())),
        accept_key,
        records: records.clone(),
    };
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let handler = server.new_client(None);
            let cfg = config.clone();
            tokio::spawn(async move {
                let _ = server::run_stream(cfg, socket, handler).await;
            });
        }
    });
    TestServerHandle {
        addr,
        records,
        task,
    }
}

fn empty_env() -> HashMap<String, String> {
    HashMap::new()
}

fn password_connection(port: u16, username: &str, password: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig::new(
        "c1",
        "Test",
        "127.0.0.1",
        port,
        username,
        AuthType::Password,
    );
    c.password = Some(password.to_string());
    c
}

fn key_connection(
    port: u16,
    key_path: &std::path::Path,
    passphrase: Option<&str>,
) -> ConnectionConfig {
    let mut c = ConnectionConfig::new("c2", "Key Test", "127.0.0.1", port, "tester", AuthType::Key);
    c.private_key_path = Some(key_path.to_string_lossy().to_string());
    c.passphrase = passphrase.map(str::to_string);
    c
}

fn plan_for(connection: &ConnectionConfig, home: &std::path::Path) -> ConnectPlan {
    build_connect_config(connection, &AuthOptions::new(home, empty_env())).unwrap()
}

async fn wait_for<F>(
    rx: &mut UnboundedReceiver<SshEvent>,
    timeout_ms: u64,
    predicate: F,
) -> SshEvent
where
    F: Fn(&SshEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for SSH event");
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(event)) if predicate(&event) => return event,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("SSH event channel closed"),
            Err(_) => panic!("timed out waiting for SSH event"),
        }
    }
}

async fn connect_session(
    plan: ConnectPlan,
    store: Arc<KnownHostsStore>,
    cols: u16,
    rows: u16,
) -> (SshHandle, UnboundedReceiver<SshEvent>) {
    let (handle, mut rx) = spawn_terminal_session(plan, store, cols, rows);
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Connected)).await;
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::ShellReady)).await;
    (handle, rx)
}

#[tokio::test]
async fn password_login_opens_pty_echoes_data_resizes_and_disconnects() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "secret"),
        dir.path(),
    );

    let (handle, mut rx) = spawn_terminal_session(plan, store.clone(), 90, 30);

    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Connected)).await;
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::ShellReady)).await;
    let hello = wait_for(
        &mut rx,
        5000,
        |e| matches!(e, SshEvent::Data(d) if String::from_utf8_lossy(d).contains("hello shell")),
    )
    .await;
    assert!(matches!(hello, SshEvent::Data(_)));

    // Requested PTY size and terminal type.
    let pty = server.records.pty.lock().unwrap().clone();
    assert_eq!(pty, vec![(90, 30, "xterm-256color".to_string())]);

    assert!(handle.send_input(b"hi\r".to_vec()));
    wait_for(
        &mut rx,
        5000,
        |e| matches!(e, SshEvent::Data(d) if String::from_utf8_lossy(d).contains("echo:hi\r")),
    )
    .await;
    assert_eq!(server.records.data.lock().unwrap()[0], b"hi\r");

    assert!(handle.resize(120, 40));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if server.records.windows.lock().unwrap().contains(&(120, 40)) {
            break;
        }
        assert!(Instant::now() < deadline, "resize was not delivered");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    handle.close();
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Closed)).await;
    assert!(handle.is_closed());

    // TOFU host key was pinned on first connect.
    let raw = std::fs::read_to_string(dir.path().join("known_hosts.json")).unwrap();
    let parsed = parse_known_hosts(&raw).unwrap();
    let key_id = known_host_key_id("127.0.0.1", server.addr.port());
    assert!(parsed.contains_key(&key_id));
    assert!(parsed[&key_id].fingerprint.starts_with("SHA256:"));
}

#[tokio::test]
async fn second_connection_with_same_key_is_trusted() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "secret"),
        dir.path(),
    );

    for _ in 0..2 {
        let (handle, mut rx) = connect_session(plan.clone(), store.clone(), 80, 24).await;
        handle.close();
        wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Closed)).await;
    }
    let parsed =
        parse_known_hosts(&std::fs::read_to_string(dir.path().join("known_hosts.json")).unwrap())
            .unwrap();
    let entry = &parsed[&known_host_key_id("127.0.0.1", server.addr.port())];
    assert_eq!(entry.first_seen, entry.last_seen);
}

#[tokio::test]
async fn wrong_password_is_classified_as_authentication_error() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "wrong"),
        dir.path(),
    );

    let (handle, mut rx) = spawn_terminal_session(plan, store, 80, 24);
    let event = wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Error { .. })).await;
    match event {
        SshEvent::Error { kind, message } => {
            assert_eq!(kind, SshErrorKind::Authentication);
            assert!(message.contains("Authentication failed"), "{message}");
        }
        other => panic!("unexpected event {other:?}"),
    }
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Closed)).await;
    assert!(handle.is_closed());
}

#[tokio::test]
async fn ed25519_key_login_without_and_with_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = rand::rng();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let public = key.public_key().clone();
    let key_path = dir.path().join("id_ed25519");
    let openssh = key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .unwrap();
    std::fs::write(&key_path, openssh.as_str()).unwrap();

    let server = start_server(None, Some(public)).await;
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let plan = plan_for(
        &key_connection(server.addr.port(), &key_path, None),
        dir.path(),
    );
    let (handle, mut rx) = connect_session(plan, store.clone(), 80, 24).await;
    handle.send_input(b"key\r".to_vec());
    wait_for(
        &mut rx,
        5000,
        |e| matches!(e, SshEvent::Data(d) if String::from_utf8_lossy(d).contains("echo:key")),
    )
    .await;
    handle.close();
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Closed)).await;

    // Encrypted key with the correct passphrase also works.
    let encrypted = key.encrypt(&mut rng, "passphrase").unwrap();
    let encrypted_path = dir.path().join("id_ed25519_enc");
    std::fs::write(
        &encrypted_path,
        encrypted
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap()
            .as_str(),
    )
    .unwrap();
    let enc_plan = plan_for(
        &key_connection(server.addr.port(), &encrypted_path, Some("passphrase")),
        dir.path(),
    );
    let (enc_handle, mut enc_rx) = connect_session(enc_plan, store.clone(), 80, 24).await;
    enc_handle.close();
    wait_for(&mut enc_rx, 5000, |e| matches!(e, SshEvent::Closed)).await;

    // Wrong passphrase fails before authentication with a clear parse error.
    let bad_plan = plan_for(
        &key_connection(server.addr.port(), &encrypted_path, Some("nope")),
        dir.path(),
    );
    let (_bad_handle, mut bad_rx) = spawn_terminal_session(bad_plan, store, 80, 24);
    let event = wait_for(&mut bad_rx, 5000, |e| matches!(e, SshEvent::Error { .. })).await;
    match event {
        SshEvent::Error { kind, message } => {
            assert_eq!(kind, SshErrorKind::Authentication);
            assert!(message.contains("Could not parse private key"), "{message}");
            assert!(message.contains("id_ed25519_enc"), "{message}");
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[tokio::test]
async fn host_key_mismatch_is_rejected_before_authentication() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("known_hosts.json");
    let key_id = known_host_key_id("127.0.0.1", server.addr.port());
    std::fs::write(
        &file,
        format!(
            r#"{{"{key_id}":{{"fingerprint":"SHA256:wrong","firstSeen":"2026-01-01T00:00:00.000Z","lastSeen":"2026-01-01T00:00:00.000Z"}}}}"#
        ),
    )
    .unwrap();
    let store = Arc::new(KnownHostsStore::new(&file));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "secret"),
        dir.path(),
    );
    let (_handle, mut rx) = spawn_terminal_session(plan, store, 80, 24);

    let event = wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Error { .. })).await;
    match event {
        SshEvent::Error { kind, message } => {
            assert_eq!(kind, SshErrorKind::HostKey);
            assert!(message.contains("changed"), "{message}");
            assert!(message.contains("SHA256:wrong"), "{message}");
        }
        other => panic!("unexpected event {other:?}"),
    }
    // No authentication attempt was made against the server.
    assert!(server.records.pty.lock().unwrap().is_empty());
    assert!(server.records.data.lock().unwrap().is_empty());
    // Pre-existing known_hosts entry is unchanged.
    let parsed = parse_known_hosts(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(parsed[&key_id].fingerprint, "SHA256:wrong");
}

#[tokio::test]
async fn corrupt_known_hosts_fails_closed() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("known_hosts.json");
    std::fs::write(&file, "{corrupt").unwrap();
    let store = Arc::new(KnownHostsStore::new(&file));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "secret"),
        dir.path(),
    );
    let (_handle, mut rx) = spawn_terminal_session(plan, store, 80, 24);

    let event = wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Error { .. })).await;
    match event {
        SshEvent::Error { kind, message } => {
            assert_eq!(kind, SshErrorKind::HostKey);
            assert!(message.contains("Could not read"), "{message}");
        }
        other => panic!("unexpected event {other:?}"),
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{corrupt");
}

#[tokio::test]
async fn connection_timeout_is_classified() {
    // A TCP listener that accepts connections but never speaks SSH causes the
    // handshake to stall until ready_timeout.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _hold = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let mut plan = plan_for(
        &password_connection(addr.port(), "tester", "secret"),
        dir.path(),
    );
    plan.ready_timeout = Duration::from_millis(150);
    let (_handle, mut rx) = spawn_terminal_session(plan, store, 80, 24);

    let event = wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Error { .. })).await;
    match event {
        SshEvent::Error { kind, message } => {
            assert_eq!(kind, SshErrorKind::Timeout, "{message}");
            assert!(message.contains("Timed out"), "{message}");
        }
        other => panic!("unexpected event {other:?}"),
    }
}

#[tokio::test]
async fn remote_shell_exit_emits_shell_closed_then_closed() {
    let server = start_server(Some(("tester", "secret")), None).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(KnownHostsStore::new(dir.path().join("known_hosts.json")));
    let plan = plan_for(
        &password_connection(server.addr.port(), "tester", "secret"),
        dir.path(),
    );
    let (handle, mut rx) = connect_session(plan, store, 80, 24).await;

    assert!(handle.send_input(b"exit\n".to_vec()));
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::ShellClosed)).await;
    wait_for(&mut rx, 5000, |e| matches!(e, SshEvent::Closed)).await;
    assert!(handle.is_closed());
}

#[test]
fn ssh_handle_can_be_driven_without_network_for_tests() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let closed = CancellationToken::new();
    let handle = SshHandle::from_parts(tx, closed.clone());
    assert!(handle.send_input(b"x".to_vec()));
    assert!(matches!(rx.try_recv(), Ok(SshCommand::Input(data)) if data == b"x"));
    assert!(handle.resize(0, 0));
    assert!(matches!(
        rx.try_recv(),
        Ok(SshCommand::Resize { cols: 1, rows: 1 })
    ));
    handle.close();
    assert!(matches!(rx.try_recv(), Ok(SshCommand::Close)));
    assert!(!handle.is_closed());
    closed.cancel();
    assert!(handle.is_closed());
}

// Keep imports used for cross-checking types in tests.
#[allow(dead_code)]
fn _type_checks(_: Option<RemoteEntry>, _: Option<PublicKeyOrCertificate>) {}
