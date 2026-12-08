use crate::error::AppError;
use crate::known_hosts::{self, Verdict};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use russh::client::{self, Handle};
use russh::keys::{Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

// Every critical section on the std mutexes here is a single assignment/push/drain, so a poisoned
// lock is safe to recover.
use crate::util::lock_recover as lock;

/// Frontend-supplied SSH tunnel config; secrets are plaintext on this wire (obfuscation only applies to the persisted registry copy).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_method: String, // "password" | "key"
    pub password: String,
    pub private_key_path: String,
    pub passphrase: String,
    #[serde(default)]
    pub local_port: Option<u16>,
}

/// Details of a rejected host key, stashed by `check_server_key` for `open()` to turn into a
/// user-facing `AppError` — `check_server_key`'s own return type (`russh::Error`) can't carry them.
#[derive(Debug, Clone)]
struct HostKeyMismatch {
    previous_key_type: String,
    previous_fingerprint: String,
    presented_key_type: String,
    presented_fingerprint: String,
}

/// TOFU host key check, OpenSSH `known_hosts`-style: the first key seen is trusted; a later mismatch rejects the handshake and fills `mismatch`.
struct ClientHandler {
    host: String,
    port: u16,
    known_hosts_path: PathBuf,
    mismatch: Arc<Mutex<Option<HostKeyMismatch>>>,
}

/// SHA-256 host key fingerprint as unpadded base64 (no `SHA256:` prefix) — the format russh 0.44
/// produced, kept so `known_hosts` entries saved by earlier versions still match.
fn host_key_fingerprint(key: &russh::keys::PublicKey) -> String {
    STANDARD_NO_PAD.encode(key.fingerprint(HashAlg::Sha256).as_bytes())
}

/// Key type label as russh 0.44 stored it: for RSA, the negotiated signature algorithm
/// (`rsa-sha2-512` / `rsa-sha2-256` / `ssh-rsa`); otherwise the key algorithm (`ssh-ed25519`, ...).
fn host_key_type(algorithm: Algorithm, hash_alg: Option<HashAlg>) -> String {
    match algorithm {
        Algorithm::Rsa { .. } => Algorithm::Rsa { hash: hash_alg }.as_str().to_string(),
        other => other.as_str().to_string(),
    }
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let hash_alg = match server_key {
            PublicKeyOrCertificate::PublicKey { hash_alg, .. } => *hash_alg,
            PublicKeyOrCertificate::Certificate(_) => None,
        };
        let server_public_key = server_key.public_key();
        let key_type = host_key_type(server_public_key.algorithm(), hash_alg);
        let fingerprint = host_key_fingerprint(&server_public_key);

        // A corrupt/unreadable store must fail closed (reject), not silently fall back to trusting
        // everything — that would defeat the whole point of pinning.
        let Ok(list) = known_hosts::load(&self.known_hosts_path) else {
            *lock(&self.mismatch) = Some(HostKeyMismatch {
                previous_key_type: "?".into(),
                previous_fingerprint: "(could not read known_hosts store)".into(),
                presented_key_type: key_type,
                presented_fingerprint: fingerprint,
            });
            return Ok(false);
        };

        match known_hosts::verify(&list, &self.host, self.port, &key_type, &fingerprint) {
            Verdict::Match => Ok(true),
            Verdict::FirstUse => {
                let updated = known_hosts::upsert(list, &self.host, self.port, &key_type, &fingerprint);
                if let Err(e) = known_hosts::save(&self.known_hosts_path, &updated) {
                    eprintln!("ssh tunnel: failed to persist trusted host key for {}:{}: {e}", self.host, self.port);
                }
                Ok(true)
            }
            Verdict::Mismatch { previous_key_type, previous_fingerprint } => {
                *lock(&self.mismatch) = Some(HostKeyMismatch {
                    previous_key_type,
                    previous_fingerprint,
                    presented_key_type: key_type,
                    presented_fingerprint: fingerprint,
                });
                Ok(false)
            }
        }
    }
}

/// Owns the accept-loop task plus every in-flight forward task; dropping it aborts all of them immediately.
#[derive(Debug)]
pub struct SshTunnelHandle {
    pub local_port: u16,
    task: JoinHandle<()>,
    forwards: Arc<Mutex<Vec<JoinHandle<()>>>>,
    shared: Arc<Shared>,
}

impl SshTunnelHandle {
    /// True while the SSH session is closed (dropped and not re-established yet).
    pub fn is_down(&self) -> bool {
        lock(&self.shared.snap).session.is_closed()
    }

    /// `host:port` of the SSH server (no credentials).
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.shared.cfg.host, self.shared.cfg.port)
    }

    /// How many full reopen cycles (all backoff attempts) have been run.
    #[cfg(test)]
    fn reopen_cycles(&self) -> usize {
        self.shared.cycles.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for SshTunnelHandle {
    fn drop(&mut self) {
        self.task.abort();
        for handle in lock(&self.forwards).drain(..) {
            handle.abort();
        }
    }
}

/// How long to wait before each of the (at most three) attempts to re-establish a dropped SSH session.
pub const REOPEN_BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];

/// Upper bound for connecting + authenticating an SSH session, and for opening one forwarding channel.
pub const SSH_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// After a reopen cycle fails, new connections fail immediately for this long instead of retrying.
const REOPEN_FAIL_WINDOW: Duration = Duration::from_secs(5);

type SshSession = Handle<ClientHandler>;

/// Connects and authenticates one SSH session (no forwarding yet), within `timeout`.
async fn connect_session(cfg: &SshTunnelConfig, known_hosts_path: &Path, timeout: Duration) -> Result<SshSession, AppError> {
    tokio::time::timeout(timeout, connect_session_inner(cfg, known_hosts_path))
        .await
        .map_err(|_| AppError::SshTunnel(format!("timed out connecting to {}:{}", cfg.host, cfg.port)))?
}

async fn connect_session_inner(cfg: &SshTunnelConfig, known_hosts_path: &Path) -> Result<SshSession, AppError> {
    // Keepalives detect a half-open session (NAT timeout, cable pulled) that never reports a close.
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    });
    let mismatch: Arc<Mutex<Option<HostKeyMismatch>>> = Arc::new(Mutex::new(None));
    let handler = ClientHandler {
        host: cfg.host.clone(),
        port: cfg.port,
        known_hosts_path: known_hosts_path.to_path_buf(),
        mismatch: mismatch.clone(),
    };
    let mut session = client::connect(config, (cfg.host.as_str(), cfg.port), handler)
        .await
        .map_err(|e| match lock(&mismatch).take() {
            Some(m) => AppError::SshTunnel(format!(
                "SSH host key for {}:{} does not match the previously trusted key (expected {} fingerprint {}, got {} fingerprint {}). This could mean the server was reinstalled, or that the connection is being intercepted. If you trust this host, use \"Forget host key\" in the connection settings and reconnect.",
                cfg.host, cfg.port, m.previous_key_type, m.previous_fingerprint, m.presented_key_type, m.presented_fingerprint
            )),
            None => AppError::SshTunnel(e.to_string()),
        })?;

    let authenticated = match cfg.auth_method.as_str() {
        "key" => {
            let key_pair = russh::keys::load_secret_key(
                &cfg.private_key_path,
                if cfg.passphrase.is_empty() {
                    None
                } else {
                    Some(cfg.passphrase.as_str())
                },
            )
            .map_err(|e| AppError::SshTunnel(format!("failed to load private key: {e}")))?;
            // RSA keys sign with the strongest hash the server advertises (rsa-sha2-512/256); ignored for other key types.
            let rsa_hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(|e| AppError::SshTunnel(e.to_string()))?
                .flatten();
            session
                .authenticate_publickey(&cfg.user, PrivateKeyWithHashAlg::new(Arc::new(key_pair), rsa_hash))
                .await
                .map_err(|e| AppError::SshTunnel(e.to_string()))?
                .success()
        }
        "password" => session
            .authenticate_password(&cfg.user, &cfg.password)
            .await
            .map_err(|e| AppError::SshTunnel(e.to_string()))?
            .success(),
        other => {
            return Err(AppError::SshTunnel(format!(
                "unknown SSH auth_method \"{other}\" (expected \"password\" or \"key\")"
            )));
        }
    };
    if !authenticated {
        return Err(AppError::SshTunnel("SSH authentication rejected".into()));
    }

    Ok(session)
}

pub async fn open(
    cfg: &SshTunnelConfig,
    remote_host: &str,
    remote_port: u16,
    known_hosts_path: &Path,
) -> Result<SshTunnelHandle, AppError> {
    open_with_backoff(cfg, remote_host, remote_port, known_hosts_path, REOPEN_BACKOFF.to_vec()).await
}

pub async fn open_with_backoff(
    cfg: &SshTunnelConfig,
    remote_host: &str,
    remote_port: u16,
    known_hosts_path: &Path,
    backoff: Vec<Duration>,
) -> Result<SshTunnelHandle, AppError> {
    open_with_timeouts(cfg, remote_host, remote_port, known_hosts_path, backoff, SSH_IO_TIMEOUT).await
}

/// `open` with an explicit reopen schedule: when the SSH session drops, the tunnel re-establishes it
/// (one attempt per entry, sleeping that long first) on the same `local_port`, so the driver's
/// pooled connections just reconnect to the address they already know.
async fn open_with_timeouts(
    cfg: &SshTunnelConfig,
    remote_host: &str,
    remote_port: u16,
    known_hosts_path: &Path,
    backoff: Vec<Duration>,
    io_timeout: Duration,
) -> Result<SshTunnelHandle, AppError> {
    let session = connect_session(cfg, known_hosts_path, io_timeout).await?;

    let wanted = cfg.local_port.unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", wanted)).await.map_err(|e| {
        AppError::SshTunnel(if wanted == 0 {
            format!("failed to bind local port: {e}")
        } else {
            format!("local port {wanted} is unavailable ({e}) — pick another one or leave it empty")
        })
    })?;
    let local_port = listener
        .local_addr()
        .map_err(|e| AppError::SshTunnel(e.to_string()))?
        .port();

    let shared = Arc::new(Shared {
        snap: Mutex::new(Snapshot { session: Arc::new(session), failed_at: None }),
        reopen_lock: tokio::sync::Mutex::new(()),
        cycles: std::sync::atomic::AtomicUsize::new(0),
        cfg: cfg.clone(),
        known_hosts_path: known_hosts_path.to_path_buf(),
        backoff,
        io_timeout,
        fail_window: REOPEN_FAIL_WINDOW,
    });
    let handle_shared = shared.clone();
    let remote_host = remote_host.to_string();
    let forwards: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let forwards_for_loop = forwards.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((local_stream, _)) = listener.accept().await else {
                break;
            };
            let shared = shared.clone();
            let remote_host = remote_host.clone();
            let handle = tokio::spawn(async move {
                if let Err(e) = forward_one(shared, local_stream, &remote_host, remote_port).await {
                    tracing::warn!("ssh tunnel: forward to {remote_host}:{remote_port} failed: {e}");
                }
            });
            let mut guard = lock(&forwards_for_loop);
            guard.retain(|h| !h.is_finished());
            guard.push(handle);
        }
    });

    Ok(SshTunnelHandle { local_port, task, forwards, shared: handle_shared })
}

/// The current SSH session. Guarded by a plain mutex that is only ever held for a clone or an
/// assignment - never across a sleep or I/O - so reading it never waits for a reopen.
struct Snapshot {
    session: Arc<SshSession>,
    /// When the last reopen cycle failed completely.
    failed_at: Option<Instant>,
}

/// Everything needed to re-establish the SSH session after it drops.
struct Shared {
    snap: Mutex<Snapshot>,
    /// Held by whoever is running a reopen cycle; other connections queue on it and then reuse its outcome.
    reopen_lock: tokio::sync::Mutex<()>,
    cycles: std::sync::atomic::AtomicUsize,
    cfg: SshTunnelConfig,
    known_hosts_path: PathBuf,
    backoff: Vec<Duration>,
    io_timeout: Duration,
    fail_window: Duration,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").field("host", &self.cfg.host).field("port", &self.cfg.port).finish()
    }
}

impl Shared {
    fn current(&self) -> Arc<SshSession> {
        lock(&self.snap).session.clone()
    }

    /// `Some(err)` while the last reopen cycle failed less than `fail_window` ago for this `stale` session.
    fn recent_failure(&self, stale: &Arc<SshSession>) -> Option<AppError> {
        let g = lock(&self.snap);
        let recent = g.failed_at.is_some_and(|t| t.elapsed() < self.fail_window);
        (recent && Arc::ptr_eq(&g.session, stale) && g.session.is_closed()).then(|| self.down_error())
    }

    fn down_error(&self) -> AppError {
        AppError::SshTunnel(format!("SSH tunnel to {}:{} is down; reconnecting failed", self.cfg.host, self.cfg.port))
    }

    /// Replaces the dropped `stale` session. One cycle runs at a time; connections that arrive
    /// meanwhile wait for it and share its outcome, and for a few seconds after a failed cycle
    /// new arrivals fail at once rather than start another.
    async fn reopen(&self, stale: &Arc<SshSession>) -> Result<Arc<SshSession>, AppError> {
        if let Some(e) = self.recent_failure(stale) {
            return Err(e);
        }
        let _cycle = self.reopen_lock.lock().await;
        {
            let g = lock(&self.snap);
            if !Arc::ptr_eq(&g.session, stale) || !g.session.is_closed() {
                return Ok(g.session.clone()); // somebody else already reopened it
            }
        }
        if let Some(e) = self.recent_failure(stale) {
            return Err(e); // the cycle we queued behind failed
        }
        self.cycles.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut last = AppError::SshTunnel("SSH session closed".into());
        for (attempt, delay) in self.backoff.iter().enumerate() {
            tokio::time::sleep(*delay).await;
            match connect_session(&self.cfg, &self.known_hosts_path, self.io_timeout).await {
                Ok(fresh) => {
                    tracing::info!("ssh tunnel: re-established after {} attempt(s)", attempt + 1);
                    let fresh = Arc::new(fresh);
                    let mut g = lock(&self.snap);
                    g.session = fresh.clone();
                    g.failed_at = None;
                    return Ok(fresh);
                }
                Err(e) => {
                    tracing::warn!("ssh tunnel: reopen attempt {} failed: {e}", attempt + 1);
                    last = e;
                }
            }
        }
        lock(&self.snap).failed_at = Some(Instant::now());
        let _ = last; // the specific cause is in the log; callers get the stable "is down" message
        Err(self.down_error())
    }

    async fn open_on(&self, session: &SshSession, remote_host: &str, remote_port: u16) -> Result<russh::Channel<client::Msg>, AppError> {
        match tokio::time::timeout(
            self.io_timeout,
            session.channel_open_direct_tcpip(remote_host, remote_port as u32, "127.0.0.1", 0),
        )
        .await
        {
            Ok(Ok(c)) => Ok(c),
            Ok(Err(e)) => Err(AppError::SshTunnel(e.to_string())),
            Err(_) => Err(AppError::SshTunnel("timed out opening an SSH channel".into())),
        }
    }

    /// Opens a `direct-tcpip` channel, re-establishing the SSH session first when it has dropped.
    async fn open_channel(&self, remote_host: &str, remote_port: u16) -> Result<russh::Channel<client::Msg>, AppError> {
        let session = self.current();
        if !session.is_closed() {
            match self.open_on(&session, remote_host, remote_port).await {
                Ok(c) => return Ok(c),
                // The target refused the forward (or it timed out) but the SSH session is fine: not a reopen case.
                Err(e) if !session.is_closed() => return Err(e),
                Err(_) => {}
            }
        }
        let fresh = self.reopen(&session).await?;
        self.open_on(&fresh, remote_host, remote_port).await
    }
}

/// Mongo's driver opens a connection pool, not one socket — every accepted local connection gets
/// its own `direct-tcpip` channel, forwarded independently.
async fn forward_one(
    shared: Arc<Shared>,
    mut local: TcpStream,
    remote_host: &str,
    remote_port: u16,
) -> Result<(), AppError> {
    let channel = shared.open_channel(remote_host, remote_port).await?;
    let mut ssh_stream = channel.into_stream();
    let _ = tokio::io::copy_bidirectional(&mut local, &mut ssh_stream).await;
    Ok(())
}

#[cfg(test)]
mod tests;
