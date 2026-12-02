use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use ssh2::Session;

use crate::connection::{ConnectionConfig, SshAuthType, SshTunnelConfig};
use crate::error::CatableError;

pub struct TunnelSession {
    local_port: u16,
    shutdown: Arc<AtomicBool>,
}

impl TunnelSession {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn close(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl Drop for TunnelSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn connect_ssh_session(tunnel: &SshTunnelConfig) -> Result<Session, CatableError> {
    let addr = format!("{}:{}", tunnel.host, tunnel.port);
    let socket_addrs = addr
        .to_socket_addrs()
        .map_err(|e| CatableError::Tunnel(format!("Failed to resolve SSH host '{addr}': {e}")))?;

    let mut last_err = None;
    let mut tcp_stream = None;

    for candidate in socket_addrs {
        match TcpStream::connect_timeout(&candidate, Duration::from_secs(10)) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(15)));
                tcp_stream = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }

    let tcp = tcp_stream.ok_or_else(|| {
        CatableError::Tunnel(format!(
            "Failed to connect to SSH host '{addr}': {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "Connection timed out".into())
        ))
    })?;

    let mut sess = Session::new().map_err(|e| CatableError::Tunnel(e.to_string()))?;
    sess.set_tcp_stream(tcp);
    sess.handshake()
        .map_err(|e| CatableError::Tunnel(format!("SSH handshake failed with '{addr}': {e}")))?;

    // No credential leaves this machine until the server has proved who it is.
    crate::ssh_hosts::verify(&sess, &tunnel.host, tunnel.port)?;

    match tunnel.auth_type {
        SshAuthType::Password => {
            let pass = tunnel.password.as_deref().ok_or_else(|| {
                CatableError::Tunnel("Password authentication requires a password".into())
            })?;
            sess.userauth_password(&tunnel.user, pass).map_err(|e| {
                CatableError::Tunnel(format!("SSH password authentication failed: {e}"))
            })?;
        }
        SshAuthType::PrivateKey => {
            let key_path = tunnel
                .key_path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .ok_or_else(|| {
                    CatableError::Tunnel("Private key authentication requires a key path".into())
                })?;

            let expanded_path = if let Some(rest) = key_path.strip_prefix("~/") {
                if let Ok(home) = std::env::var("HOME") {
                    Path::new(&home).join(rest)
                } else {
                    Path::new(key_path).to_path_buf()
                }
            } else {
                Path::new(key_path).to_path_buf()
            };

            if !expanded_path.exists() {
                return Err(CatableError::Tunnel(format!(
                    "Private key file not found at: {}",
                    expanded_path.display()
                )));
            }

            let passphrase = tunnel.key_passphrase.as_deref();
            sess.userauth_pubkey_file(&tunnel.user, None, &expanded_path, passphrase)
                .map_err(|e| {
                    CatableError::Tunnel(format!("SSH private key authentication failed: {e}"))
                })?;
        }
        SshAuthType::Agent => {
            let mut agent = sess.agent().map_err(|e| {
                CatableError::Tunnel(format!("Failed to connect to SSH agent: {e}"))
            })?;
            agent
                .connect()
                .map_err(|e| CatableError::Tunnel(format!("SSH agent connection error: {e}")))?;
            agent.list_identities().map_err(|e| {
                CatableError::Tunnel(format!("Failed to list SSH agent identities: {e}"))
            })?;

            let mut authed = false;
            for identity in agent.identities().unwrap_or_default() {
                if agent.userauth(&tunnel.user, &identity).is_ok() {
                    authed = true;
                    break;
                }
            }

            if !authed {
                return Err(CatableError::Tunnel(
                    "No valid identity found in SSH agent for user".into(),
                ));
            }
        }
    }

    if !sess.authenticated() {
        return Err(CatableError::Tunnel(
            "SSH authentication was rejected".into(),
        ));
    }

    Ok(sess)
}

/// Runs the SSH handshake and reports success/failure plus round-trip time.
pub fn test_ssh_tunnel_report(config: &SshTunnelConfig) -> SshTestResult {
    let start = std::time::Instant::now();
    match connect_ssh_session(config) {
        Ok(_) => SshTestResult {
            success: true,
            message: "SSH handshake established successfully.".into(),
            latency_ms: start.elapsed().as_millis() as u64,
        },
        Err(e) => SshTestResult {
            success: false,
            message: e.to_string(),
            latency_ms: start.elapsed().as_millis() as u64,
        },
    }
}

pub fn test_ssh_tunnel(config: &SshTunnelConfig) -> Result<(), CatableError> {
    let _sess = connect_ssh_session(config)?;
    Ok(())
}

/// Result of an SSH handshake test (serialized to the UI).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SshTestResult {
    pub success: bool,
    pub message: String,
    pub latency_ms: u64,
}

/// Non-blocking wrapper: the ssh2 handshake runs on the blocking pool.
pub async fn open_tunnel_async(conn: &ConnectionConfig) -> Result<TunnelSession, CatableError> {
    let conn = conn.clone();
    tokio::task::spawn_blocking(move || open_tunnel(&conn))
        .await
        .map_err(|e| CatableError::Tunnel(format!("tunnel task failed: {e}")))?
}

/// How long a forwarded connection may take to open its channel on the bastion.
const CHANNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Idle sleep between polls of a forwarded connection (both directions empty).
const POLL_INTERVAL: Duration = Duration::from_millis(2);

fn is_would_block(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Opens a direct-tcpip channel on a non-blocking session, retrying while libssh2
/// reports EAGAIN.
fn open_channel(
    sess: &Session,
    host: &str,
    port: u16,
    shutdown: &AtomicBool,
) -> Result<ssh2::Channel, CatableError> {
    let started = std::time::Instant::now();
    loop {
        match sess.channel_direct_tcpip(host, port, None) {
            Ok(channel) => return Ok(channel),
            Err(e) => {
                let io = std::io::Error::from(e);
                if !is_would_block(&io) {
                    return Err(CatableError::Tunnel(format!(
                        "Cannot open channel to {host}:{port} via bastion: {io}"
                    )));
                }
                if shutdown.load(Ordering::Relaxed) || started.elapsed() > CHANNEL_OPEN_TIMEOUT {
                    return Err(CatableError::Tunnel(format!(
                        "Timed out opening channel to {host}:{port} via bastion"
                    )));
                }
                thread::sleep(POLL_INTERVAL);
            }
        }
    }
}

/// `write_all` for a non-blocking channel: retries on EAGAIN until everything is
/// written, the tunnel is closed, or the channel fails.
fn write_all_channel(
    channel: &mut ssh2::Channel,
    mut data: &[u8],
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    while !data.is_empty() {
        match channel.write(data) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => data = data.get(n..).unwrap_or_default(),
            Err(e) if is_would_block(&e) => {
                if shutdown.load(Ordering::Relaxed) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Pumps bytes both ways until either side closes. The SSH session is non-blocking, so a
/// quiet remote can never stall bytes that the local client still wants to send (and vice
/// versa); the local socket is blocking with a short read timeout for the same reason.
fn pump(
    mut local: TcpStream,
    mut channel: ssh2::Channel,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    local.set_nodelay(true)?;
    local.set_read_timeout(Some(POLL_INTERVAL))?;
    let mut buf = [0u8; 16 * 1024];

    while !shutdown.load(Ordering::Relaxed) {
        let mut active = false;

        // Local -> remote
        match local.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                active = true;
                write_all_channel(&mut channel, buf.get(..n).unwrap_or_default(), shutdown)?;
            }
            Err(e) if is_would_block(&e) => {}
            Err(e) => return Err(e),
        }

        // Remote -> local
        match channel.read(&mut buf) {
            Ok(0) => {
                if channel.eof() {
                    break;
                }
            }
            Ok(n) => {
                active = true;
                local.write_all(buf.get(..n).unwrap_or_default())?;
            }
            Err(e) if is_would_block(&e) => {}
            Err(e) => return Err(e),
        }

        if !active {
            thread::sleep(POLL_INTERVAL);
        }
    }
    let _ = channel.close();
    Ok(())
}

pub fn open_tunnel(conn: &ConnectionConfig) -> Result<TunnelSession, CatableError> {
    let tunnel_cfg = conn
        .ssh_tunnel
        .as_ref()
        .filter(|t| t.enabled)
        .ok_or_else(|| {
            CatableError::Tunnel("SSH tunnel is not enabled for this connection".into())
        })?;

    let sess = connect_ssh_session(tunnel_cfg)?;
    // Authenticated; from here on every libssh2 call must return instead of blocking, because
    // all forwarded connections share this one session.
    sess.set_blocking(false);
    let sess = Arc::new(sess);

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| CatableError::Tunnel(format!("Failed to bind local port: {e}")))?;

    let local_port = listener
        .local_addr()
        .map_err(|e| CatableError::Tunnel(e.to_string()))?
        .port();

    let _ = listener.set_nonblocking(true);

    let shutdown_signal = Arc::new(AtomicBool::new(false));
    let shutdown_clone = Arc::clone(&shutdown_signal);

    let target_host = if conn.host.trim().is_empty() {
        "127.0.0.1".to_string()
    } else {
        conn.host.clone()
    };
    let target_port = conn.effective_port();

    thread::spawn(move || {
        while !shutdown_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((local_stream, _)) => {
                    // The accepted socket must not inherit the listener's non-blocking mode.
                    if local_stream.set_nonblocking(false).is_err() {
                        continue;
                    }
                    let sess = Arc::clone(&sess);
                    let host = target_host.clone();
                    let shutdown = Arc::clone(&shutdown_clone);
                    thread::spawn(move || {
                        if let Ok(channel) = open_channel(&sess, &host, target_port, &shutdown) {
                            let _ = pump(local_stream, channel, &shutdown);
                        }
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    Ok(TunnelSession {
        local_port,
        shutdown: shutdown_signal,
    })
}
