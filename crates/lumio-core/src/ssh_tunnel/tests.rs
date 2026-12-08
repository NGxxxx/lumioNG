use super::*;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server as _, Session};
use russh::Channel;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A minimal mock SSH server: accepts a fixed username/password, and relays `direct-tcpip` opens to the test's local echo listener.
struct MockHandler;

impl server::Server for MockHandler {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        MockHandler
    }
}

impl server::Handler for MockHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && password == "testpass" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::PublicKey,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let addr = format!("{host_to_connect}:{port_to_connect}");
        let mut remote = tokio::net::TcpStream::connect(addr).await?;
        reply.accept().await;
        tokio::spawn(async move {
            let mut chan = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut chan, &mut remote).await;
        });
        Ok(())
    }
}

/// Spins up the mock SSH server presenting `key`, optionally on a fixed `port`; returns the bound port and the accept loop's abortable handle.
/// Deterministic ed25519 key from a one-byte seed — distinct seeds give distinct keys, no RNG needed.
fn ed25519_key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

async fn spawn_mock_ssh_server_with_key(port: Option<u16>, key: PrivateKey) -> (u16, tokio::task::JoinHandle<()>) {
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let listener = TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).await.unwrap();
    let bound_port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let mut server = MockHandler;
        loop {
            let Ok((stream, addr)) = listener.accept().await else {
                break;
            };
            let config = config.clone();
            let handler = server.new_client(Some(addr));
            tokio::spawn(async move {
                let _ = server::run_stream(config, stream, handler).await;
            });
        }
    });
    (bound_port, handle)
}

/// Spins up the mock SSH server on 127.0.0.1:0 with a fresh random key; returns its port.
async fn spawn_mock_ssh_server() -> u16 {
    spawn_mock_ssh_server_with_key(None, ed25519_key(1)).await.0
}

/// A local TCP echo listener standing in for "the remote Mongo host"; returns its port.
async fn spawn_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

/// Fresh, non-colliding `known_hosts.json` path for a test — cleared up front so a leftover
/// file from a previous run can't leak a stale trust entry into this one.
fn temp_known_hosts_path(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("lumiong_test_known_hosts_{name}.json"));
    let _ = std::fs::remove_file(&path);
    path
}

/// Like `spawn_mock_ssh_server_with_key`, but also hands back every accepted client's task so a
/// test can drop all live SSH sessions at once (a channel dropping abnormally) while the server keeps listening.
async fn spawn_killable_ssh_server(key: PrivateKey) -> (u16, Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>, tokio::task::JoinHandle<()>) {
    let config = Arc::new(server::Config { keys: vec![key], ..Default::default() });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let clients: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let clients_for_loop = clients.clone();
    let accept = tokio::spawn(async move {
        let mut server = MockHandler;
        loop {
            let Ok((stream, addr)) = listener.accept().await else { break };
            let config = config.clone();
            let handler = server.new_client(Some(addr));
            // The SSH server talks to an in-memory pipe that a relay task bridges to the socket:
            // aborting the relay closes the socket (the client sees the session die) and the pipe (the server session ends).
            let (server_end, relay_end) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let _ = server::run_stream(config, server_end, handler).await;
            });
            let relay = tokio::spawn(async move {
                let (mut stream, mut relay_end) = (stream, relay_end);
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut relay_end).await;
            });
            lock(&clients_for_loop).push(relay);
        }
    });
    (port, clients, accept)
}

/// Polls `cond` every 10 ms until it holds; panics after a generous 10 s.
async fn wait_until(mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "condition not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn password_cfg(ssh_port: u16) -> SshTunnelConfig {
    SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    }
}

async fn echo_roundtrip(port: u16, msg: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    conn.write_all(msg).await?;
    let mut buf = vec![0u8; msg.len()];
    tokio::time::timeout(Duration::from_secs(5), conn.read_exact(&mut buf))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "no echo"))??;
    Ok(buf)
}

#[tokio::test]
async fn binds_the_requested_local_port_and_reports_a_taken_one() {
    let (ssh_port, _clients, _accept) = spawn_killable_ssh_server(ed25519_key(2)).await;
    let echo_port = spawn_echo_server().await;
    let kh = temp_known_hosts_path("fixed_local_port");
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let cfg = SshTunnelConfig { local_port: Some(free), ..password_cfg(ssh_port) };
    let tunnel = open_with_backoff(&cfg, "127.0.0.1", echo_port, &kh, vec![]).await.unwrap();
    assert_eq!(tunnel.local_port, free);
    assert_eq!(echo_roundtrip(free, b"fixed").await.unwrap(), b"fixed");

    let Err(err) = open_with_backoff(&cfg, "127.0.0.1", echo_port, &kh, vec![]).await else {
        panic!("binding a taken port must fail");
    };
    assert!(err.to_string().contains(&format!("local port {free} is unavailable")), "{err}");
}

#[tokio::test]
async fn reopens_after_channel_drop() {
    let (ssh_port, clients, _accept) = spawn_killable_ssh_server(ed25519_key(2)).await;
    let echo_port = spawn_echo_server().await;
    let kh = temp_known_hosts_path("reopen_after_drop");
    let backoff = vec![Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(40)];
    let tunnel = open_with_backoff(&password_cfg(ssh_port), "127.0.0.1", echo_port, &kh, backoff).await.unwrap();
    let port = tunnel.local_port;
    assert_eq!(echo_roundtrip(port, b"before").await.unwrap(), b"before");

    // The SSH session dies abnormally; the server keeps accepting new ones.
    for h in lock(&clients).drain(..) {
        h.abort();
    }
    wait_until(|| tunnel.is_down()).await;

    // Same local port, new SSH session behind it.
    assert_eq!(tunnel.local_port, port);
    assert_eq!(echo_roundtrip(port, b"after").await.unwrap(), b"after");
}

#[tokio::test]
async fn gives_up_after_the_last_backoff_and_does_not_hang() {
    let (ssh_port, clients, accept) = spawn_killable_ssh_server(ed25519_key(3)).await;
    let echo_port = spawn_echo_server().await;
    let kh = temp_known_hosts_path("reopen_gives_up");
    let backoff = vec![Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(40)];
    let tunnel = open_with_backoff(&password_cfg(ssh_port), "127.0.0.1", echo_port, &kh, backoff).await.unwrap();

    // The SSH server is gone for good.
    accept.abort();
    for h in lock(&clients).drain(..) {
        h.abort();
    }
    wait_until(|| tunnel.is_down()).await;

    let started = std::time::Instant::now();
    let res = echo_roundtrip(tunnel.local_port, b"x").await;
    assert!(res.is_err(), "{res:?}");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn concurrent_connections_during_a_failed_reopen_share_one_cycle() {
    let (ssh_port, clients, accept) = spawn_killable_ssh_server(ed25519_key(4)).await;
    let echo_port = spawn_echo_server().await;
    let kh = temp_known_hosts_path("reopen_concurrent");
    let backoff = vec![Duration::from_millis(100), Duration::from_millis(200), Duration::from_millis(400)];
    let tunnel = open_with_backoff(&password_cfg(ssh_port), "127.0.0.1", echo_port, &kh, backoff).await.unwrap();

    accept.abort();
    for h in lock(&clients).drain(..) {
        h.abort();
    }
    wait_until(|| tunnel.is_down()).await;

    // A cycle takes ~700 ms; five connections arriving together must not take 5 x that.
    let started = std::time::Instant::now();
    let port = tunnel.local_port;
    let attempts: Vec<_> = (0..5).map(|_| tokio::spawn(async move { echo_roundtrip(port, b"x").await })).collect();
    for a in attempts {
        assert!(a.await.unwrap().is_err());
    }
    assert_eq!(tunnel.reopen_cycles(), 1);
    assert!(started.elapsed() < Duration::from_millis(2500), "{:?}", started.elapsed());

    // Right after the failed cycle a new connection fails at once, without another cycle.
    let again = std::time::Instant::now();
    assert!(echo_roundtrip(port, b"x").await.is_err());
    assert!(again.elapsed() < Duration::from_millis(300), "{:?}", again.elapsed());
    assert_eq!(tunnel.reopen_cycles(), 1);
}

#[tokio::test]
async fn connect_times_out_against_a_server_that_never_answers() {
    // Accepts the TCP connection but never sends an SSH banner.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let _hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            held.push(stream);
        }
    });
    let kh = temp_known_hosts_path("connect_timeout");
    let started = std::time::Instant::now();
    let err = connect_session(&password_cfg(port), &kh, Duration::from_millis(150)).await.err().expect("must time out");
    assert!(matches!(&err, AppError::SshTunnel(m) if m.contains("timed out")), "{err}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn correct_password_opens_tunnel_and_relays_bytes() {
    let ssh_port = spawn_mock_ssh_server().await;
    let echo_port = spawn_echo_server().await;
    let known_hosts_path = temp_known_hosts_path("correct_password");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let tunnel = open(&cfg, "127.0.0.1", echo_port, &known_hosts_path).await.unwrap();

    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
        .await
        .unwrap();
    conn.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    conn.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello");
}

#[tokio::test]
async fn correct_private_key_opens_tunnel_and_relays_bytes() {
    let ssh_port = spawn_mock_ssh_server().await;
    let echo_port = spawn_echo_server().await;

    // Generate an ed25519 key and write it as an unencrypted OpenSSH-readable PKCS#8 PEM
    // (`-----BEGIN PRIVATE KEY-----`), the format `load_secret_key` parses back.
    let key = ed25519_key(10);
    let mut pem = Vec::new();
    russh::keys::encode_pkcs8_pem(&key, &mut pem).unwrap();
    let key_path = std::env::temp_dir().join("lumiong_test_ssh_key_ok.pem");
    std::fs::write(&key_path, &pem).unwrap();
    let known_hosts_path = temp_known_hosts_path("correct_private_key");

    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "key".into(),
        password: String::new(),
        private_key_path: key_path.to_string_lossy().into_owned(),
        passphrase: String::new(),
        local_port: None,
    };
    let tunnel = open(&cfg, "127.0.0.1", echo_port, &known_hosts_path).await.unwrap();

    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
        .await
        .unwrap();
    conn.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    conn.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello");

    let _ = std::fs::remove_file(&key_path);
}

#[tokio::test]
async fn wrong_passphrase_on_encrypted_key_fails_with_ssh_tunnel_error() {
    let ssh_port = spawn_mock_ssh_server().await;

    // Encrypt the key with one passphrase, then attempt to load it with a different one:
    // `load_secret_key` must fail (exercising the non-empty-passphrase `Some(..)` branch).
    let key = ed25519_key(11);
    let mut pem = Vec::new();
    russh::keys::encode_pkcs8_pem_encrypted(&key, b"correct-passphrase", 4, &mut pem).unwrap();
    let key_path = std::env::temp_dir().join("lumiong_test_ssh_key_encrypted.pem");
    std::fs::write(&key_path, &pem).unwrap();
    let known_hosts_path = temp_known_hosts_path("wrong_passphrase");

    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "key".into(),
        password: String::new(),
        private_key_path: key_path.to_string_lossy().into_owned(),
        passphrase: "wrong-passphrase".into(),
        local_port: None,
    };
    let err = open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap_err();
    assert!(matches!(err, AppError::SshTunnel(_)));

    let _ = std::fs::remove_file(&key_path);
}

#[tokio::test]
async fn wrong_password_fails_with_ssh_tunnel_error() {
    let ssh_port = spawn_mock_ssh_server().await;
    let known_hosts_path = temp_known_hosts_path("wrong_password");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "wrong".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let err = open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap_err();
    assert!(matches!(err, AppError::SshTunnel(_)));
}

#[tokio::test]
async fn unknown_auth_method_fails_instead_of_silently_trying_password() {
    let ssh_port = spawn_mock_ssh_server().await;
    let known_hosts_path = temp_known_hosts_path("unknown_auth_method");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "bogus".into(),
        password: "testpass".into(), // would succeed against the mock server if silently tried
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let err = open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap_err();
    match err {
        AppError::SshTunnel(msg) => assert!(msg.contains("auth_method"), "got: {msg}"),
        other => panic!("expected AppError::SshTunnel, got {other:?}"),
    }
}

#[tokio::test]
async fn unreachable_ssh_host_fails_with_ssh_tunnel_error() {
    let known_hosts_path = temp_known_hosts_path("unreachable_host");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: 1,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "x".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let err = open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap_err();
    assert!(matches!(err, AppError::SshTunnel(_)));
}

#[tokio::test]
async fn forwards_vec_reaps_finished_handles_instead_of_growing_unbounded() {
    let ssh_port = spawn_mock_ssh_server().await;
    let echo_port = spawn_echo_server().await;
    let known_hosts_path = temp_known_hosts_path("forwards_reap");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let tunnel = open(&cfg, "127.0.0.1", echo_port, &known_hosts_path).await.unwrap();

    // Open and fully close 5 short-lived connections through the tunnel; each spawns and then
    // finishes its own forward task well before the next one starts.
    for _ in 0..5 {
        let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
            .await
            .unwrap();
        conn.write_all(b"x").await.unwrap();
        let mut buf = [0u8; 1];
        conn.read_exact(&mut buf).await.unwrap();
        drop(conn);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // One more connection triggers the accept loop's next push, which should reap the 5
    // already-finished handles instead of letting the vec grow forever.
    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
        .await
        .unwrap();
    conn.write_all(b"x").await.unwrap();
    let mut buf = [0u8; 1];
    conn.read_exact(&mut buf).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let n = lock(&tunnel.forwards).len();
    assert!(n <= 1, "expected finished forward handles to be reaped, got {n} entries");
}

#[tokio::test]
async fn drop_aborts_in_flight_forward_tasks_not_just_the_accept_loop() {
    let ssh_port = spawn_mock_ssh_server().await;
    let echo_port = spawn_echo_server().await;
    let known_hosts_path = temp_known_hosts_path("drop_aborts");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    let tunnel = open(&cfg, "127.0.0.1", echo_port, &known_hosts_path).await.unwrap();

    let mut conn = tokio::net::TcpStream::connect(("127.0.0.1", tunnel.local_port))
        .await
        .unwrap();
    conn.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    conn.read_exact(&mut buf).await.unwrap();

    drop(tunnel);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // The forward task's abort drops the local socket too; a read should see EOF/reset quickly, not hang.
    let mut probe = [0u8; 1];
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        conn.read(&mut probe),
    )
    .await;
    match result {
        Ok(Ok(0)) => {}  // EOF — the forward task was aborted, socket closed.
        Ok(Err(_)) => {} // connection reset — also evidence of closure.
        other => panic!("expected the connection to close after dropping the tunnel, got {other:?}"),
    }
}

#[test]
fn host_key_fingerprint_keeps_the_pre_upgrade_format() {
    // Expected value computed independently: unpadded base64 of SHA-256 over the key's SSH wire
    // encoding (what russh 0.44 stored). A format change would turn every saved host into a "mismatch".
    let key = ed25519_key(1);
    assert_eq!(host_key_fingerprint(key.public_key()), "fe85JkIjo8VPe+XqXJGH5Mau1EMFdK1OdKvJUFicyA8");
}

#[test]
fn host_key_type_keeps_the_pre_upgrade_names() {
    assert_eq!(host_key_type(Algorithm::Ed25519, None), "ssh-ed25519");
    assert_eq!(host_key_type(Algorithm::Rsa { hash: None }, Some(HashAlg::Sha512)), "rsa-sha2-512");
    assert_eq!(host_key_type(Algorithm::Rsa { hash: None }, Some(HashAlg::Sha256)), "rsa-sha2-256");
    assert_eq!(host_key_type(Algorithm::Rsa { hash: None }, None), "ssh-rsa");
}

#[tokio::test]
async fn first_connect_trusts_and_persists_the_host_key() {
    let ssh_port = spawn_mock_ssh_server().await;
    let known_hosts_path = temp_known_hosts_path("first_use");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap();

    let stored = known_hosts::load(&known_hosts_path).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].host, "127.0.0.1");
    assert_eq!(stored[0].port, ssh_port);
    assert_eq!(stored[0].key_type, "ssh-ed25519");
}

#[tokio::test]
async fn reconnecting_with_the_same_key_succeeds_and_does_not_duplicate_the_entry() {
    let ssh_port = spawn_mock_ssh_server().await;
    let known_hosts_path = temp_known_hosts_path("match");
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap(); // first use
    open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap(); // match

    let stored = known_hosts::load(&known_hosts_path).unwrap();
    assert_eq!(stored.len(), 1);
}

#[tokio::test]
async fn host_key_change_is_rejected_until_the_stale_entry_is_forgotten() {
    let known_hosts_path = temp_known_hosts_path("mismatch_then_forget");
    let (ssh_port, server_a) =
        spawn_mock_ssh_server_with_key(None, ed25519_key(2)).await;
    let cfg = SshTunnelConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port: ssh_port,
        user: "tester".into(),
        auth_method: "password".into(),
        password: "testpass".into(),
        private_key_path: String::new(),
        passphrase: String::new(),
        local_port: None,
    };
    open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap(); // trusts server A's key

    // Swap the server behind the same host:port for one presenting a different key —
    // simulates either a legitimate reinstall or a MITM.
    server_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (_, server_b) =
        spawn_mock_ssh_server_with_key(Some(ssh_port), ed25519_key(3)).await;

    let err = open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap_err();
    match err {
        AppError::SshTunnel(msg) => {
            assert!(msg.contains("does not match"), "got: {msg}");
            assert!(msg.contains("Forget host key"), "got: {msg}");
        }
        other => panic!("expected AppError::SshTunnel, got {other:?}"),
    }

    // Forgetting the stale entry lets the new key be trusted as first use.
    let list = known_hosts::forget(known_hosts::load(&known_hosts_path).unwrap(), "127.0.0.1", ssh_port);
    known_hosts::save(&known_hosts_path, &list).unwrap();

    open(&cfg, "127.0.0.1", 1, &known_hosts_path).await.unwrap();
    let stored = known_hosts::load(&known_hosts_path).unwrap();
    assert_eq!(stored.len(), 1);

    server_b.abort();
}
