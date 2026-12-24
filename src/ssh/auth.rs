//! Authentication planning for SSH connections.
//!
//! The pure planning step resolves `~`, discovers default keys, caches key
//! files by path + mtime + size and decides between key / agent / password
//! authentication. The actual key parsing and authentication happens in
//! `ssh::connection`.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use crate::types::{AuthType, ConnectionConfig};

pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_KEY_NAMES: [&str; 6] = [
    "id_ed25519",
    "id_ecdsa",
    "id_rsa",
    "id_dsa",
    "id_ecdsa_sk",
    "id_ed25519_sk",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentTarget {
    /// Unix domain socket from `SSH_AUTH_SOCK`.
    UnixSocket(String),
    /// Windows OpenSSH agent named pipe `\\.\pipe\openssh-ssh-agent`.
    WindowsPipe,
}

#[derive(Clone, PartialEq, Eq)]
pub enum AuthMethod {
    Password {
        password: Option<String>,
    },
    Key {
        /// The configured path as written (before `~` expansion).
        key_path: String,
        resolved_path: PathBuf,
        bytes: Arc<Vec<u8>>,
        passphrase: Option<String>,
    },
    Agent {
        target: AgentTarget,
    },
}

impl fmt::Debug for AuthMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthMethod::Password { password } => f
                .debug_struct("Password")
                .field("password", &password.as_ref().map(|_| "<redacted>"))
                .finish(),
            AuthMethod::Key {
                key_path,
                resolved_path,
                bytes,
                passphrase,
            } => f
                .debug_struct("Key")
                .field("key_path", key_path)
                .field("resolved_path", resolved_path)
                .field("bytes", &format!("<{} bytes>", bytes.len()))
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
            AuthMethod::Agent { target } => {
                f.debug_struct("Agent").field("target", target).finish()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectPlan {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub method: AuthMethod,
    pub ready_timeout: Duration,
}

impl ConnectPlan {
    pub fn key_bytes(&self) -> Option<&Arc<Vec<u8>>> {
        match &self.method {
            AuthMethod::Key { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    pub fn passphrase(&self) -> Option<&str> {
        match &self.method {
            AuthMethod::Key { passphrase, .. } => passphrase.as_deref(),
            _ => None,
        }
    }

    pub fn password(&self) -> Option<&str> {
        match &self.method {
            AuthMethod::Password { password } => password.as_deref(),
            _ => None,
        }
    }

    pub fn agent(&self) -> Option<&AgentTarget> {
        match &self.method {
            AuthMethod::Agent { target } => Some(target),
            _ => None,
        }
    }
}

/// Options for auth planning. Tests construct `AuthOptions::new(home, env)`
/// with an explicit environment so discovery never depends on the host.
#[derive(Clone, Debug)]
pub struct AuthOptions {
    pub home_dir: PathBuf,
    pub env: HashMap<String, String>,
    /// When true and no key / SSH_AUTH_SOCK exists, fall back to the Windows
    /// OpenSSH agent named pipe. Only enabled by `from_process()` on Windows.
    pub windows_agent_pipe: bool,
}

impl AuthOptions {
    pub fn new(home_dir: impl Into<PathBuf>, env: HashMap<String, String>) -> Self {
        Self {
            home_dir: home_dir.into(),
            env,
            windows_agent_pipe: false,
        }
    }

    pub fn from_env(home_dir: impl Into<PathBuf>) -> Self {
        let env = std::env::vars().collect();
        Self {
            home_dir: home_dir.into(),
            env,
            windows_agent_pipe: cfg!(windows),
        }
    }

    pub fn from_process() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self::from_env(home)
    }

    pub fn env_var(&self, key: &str) -> Option<&str> {
        self.env.get(key).map(String::as_str)
    }
}

impl Default for AuthOptions {
    fn default() -> Self {
        Self::from_process()
    }
}

struct CachedKey {
    modified: Option<std::time::SystemTime>,
    size: u64,
    bytes: Arc<Vec<u8>>,
}

static KEY_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedKey>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn read_private_key_cached(resolved_path: &Path) -> std::io::Result<Arc<Vec<u8>>> {
    let info = fs::metadata(resolved_path)?;
    let modified = info.modified().ok();
    let size = info.len();
    {
        let cache = KEY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(resolved_path) {
            if cached.modified == modified && cached.size == size {
                return Ok(cached.bytes.clone());
            }
        }
    }
    let bytes = Arc::new(fs::read(resolved_path)?);
    let mut cache = KEY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(
        resolved_path.to_path_buf(),
        CachedKey {
            modified,
            size,
            bytes: bytes.clone(),
        },
    );
    Ok(bytes)
}

/// Expand a leading `~` against the supplied home directory. `~user` forms
/// are left unchanged (only `~` and `~/...` / `~\...` are expanded).
pub fn resolve_home_path(key_path: &str, home_dir: &Path) -> PathBuf {
    if key_path == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = key_path
        .strip_prefix("~/")
        .or_else(|| key_path.strip_prefix("~\\"))
    {
        return home_dir.join(rest);
    }
    PathBuf::from(key_path)
}

/// List available default private keys in `~/.ssh/` in discovery order.
fn discover_keys(home_dir: &Path) -> Vec<PathBuf> {
    let ssh_dir = home_dir.join(".ssh");
    let mut found = Vec::new();
    for name in DEFAULT_KEY_NAMES {
        let path = ssh_dir.join(name);
        if path.exists() {
            found.push(path);
        }
    }
    found
}

/// Discover the first default SSH key, or `None` when no usable key is on
/// disk so callers can fall back to ssh-agent or a clear error.
pub fn discover_default_key(home_dir: &Path) -> Option<PathBuf> {
    discover_keys(home_dir).into_iter().next()
}

/// Build the pure connection/auth plan from a saved connection.
pub fn build_connect_config(
    connection: &ConnectionConfig,
    options: &AuthOptions,
) -> Result<ConnectPlan, String> {
    let method = match connection.auth_type {
        AuthType::Password => AuthMethod::Password {
            password: connection.password.clone().filter(|p| !p.is_empty()),
        },
        AuthType::Key => {
            let configured = connection
                .private_key_path
                .clone()
                .filter(|p| !p.is_empty());
            let discovered = if configured.is_none() {
                discover_default_key(&options.home_dir).map(|p| p.to_string_lossy().to_string())
            } else {
                None
            };
            if let Some(key_path) = configured.or(discovered) {
                let resolved_path = resolve_home_path(&key_path, &options.home_dir);
                match read_private_key_cached(&resolved_path) {
                    Ok(bytes) => AuthMethod::Key {
                        key_path,
                        resolved_path,
                        bytes,
                        passphrase: connection.passphrase.clone().filter(|p| !p.is_empty()),
                    },
                    Err(err) => {
                        return Err(format!("Could not read private key at {key_path}: {err}"));
                    }
                }
            } else if options.windows_agent_pipe {
                AuthMethod::Agent {
                    target: AgentTarget::WindowsPipe,
                }
            } else if let Some(sock) = options.env_var("SSH_AUTH_SOCK").filter(|s| !s.is_empty()) {
                AuthMethod::Agent {
                    target: AgentTarget::UnixSocket(sock.to_string()),
                }
            } else {
                return Err(
                    "No SSH private key found. Set a key path in the connection or start ssh-agent (SSH_AUTH_SOCK)."
                        .to_string(),
                );
            }
        }
    };

    Ok(ConnectPlan {
        host: connection.host.clone(),
        port: connection.port,
        username: connection.username.clone(),
        method,
        ready_timeout: READY_TIMEOUT,
    })
}
