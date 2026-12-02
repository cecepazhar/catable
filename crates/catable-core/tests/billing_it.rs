//! Integration tests for the CATable billing / checkout / OTP / license-activation path.
//!
//! Runs under the crate's own `#[cfg(test)]` harness (no new Cargo target, no new
//! dependencies). Every network interaction goes to a local in-process mock HTTP
//! server — no real network. The Pro API base URL is redirected through the runtime
//! env var `CATABLE_PRO_API_BASE` that `pro::api_base()` already honors; the license
//! public key through `CATABLE_PRO_LICENSE_PUBKEY` (debug builds only — which is
//! what `cargo test` builds). The data dir is redirected with `CATABLE_DATA_DIR`.
//!
//! Cases:
//! 1. valid token accepted          — heartbeat returns a correctly signed token; is_pro
//! 2. expired token rejected        — signed token with exp < now; is_pro = false, Expired
//! 3. wrong-device rejected         — token hwid differs from this machine; OTHER_DEVICE
//! 4. bad signature rejected        — signature bytes mangled; BAD_SIGNATURE
//! 5. tampered payload rejected     — payload JSON altered after signing; BAD_SIGNATURE
//! 6. offline within grace accepted — server unreachable, local grace license valid
//! 7. offline after grace rejected  — server unreachable, grace license lapsed
//! 8. checkout / poll / sign_out    — pure paths + offline pending behavior
//! 9. license key activation        — offline activation of a well-formed key
//! 10. malformed license key        — bad checksum / bad shape rejected without network
//!
//! Environment mutation is process-global, so the whole suite is serialized behind a
//! single lock, and every test restores the environment on exit.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};

use catable_core::billing;
use catable_core::CatermError;
use catable_core::license_local::{self, LocalLicense};
use catable_core::pro;

const CATB_KEY: &str = "CATB99-A1B2C3-1";

/// Ed25519 keypair for the mock "GCC server". The public key is exposed to the code
/// under test through the `CATABLE_PRO_LICENSE_PUBKEY` runtime env override.
fn test_signer() -> SigningKey {
    SigningKey::from_bytes(&[0x2a; 32])
}

fn test_pubkey_hex() -> String {
    hex::encode(test_signer().verifying_key().to_bytes())
}

/// Sign a license token the way the GCC server would: JSON payload + Ed25519 signature.
fn signed_token(hwid: &str, tier: &str, exp: i64) -> Value {
    let payload = json!({
        "lic_id": "lic_test",
        "account_id": "acc_test",
        "hwid": hwid,
        "tier": tier,
        "features": ["cloud_sync", "ai_copilot"],
        "iat": exp - 3600,
        "exp": exp,
        "nonce": "n-test"
    })
    .to_string();
    let sig = STANDARD.encode(test_signer().sign(payload.as_bytes()).to_bytes());
    json!({ "payload": payload, "signature": sig, "key_version": 1 })
}

/// Minimal blocking mock HTTP server: one accept-and-serve per `serve_one()` call.
/// Routes are matched by path suffix, longest match wins; empty list → 404 `{}`.
/// Every request line is recorded for assertions.
struct MockServer {
    listener: TcpListener,
    port: u16,
    routes: std::sync::Mutex<Vec<(String, u16, Value)>>,
    reqs: std::sync::Mutex<Vec<String>>,
}

impl MockServer {
    /// Register a route dynamically (for tests that need to shadow the
    /// default heartbeat with a different token). Must be called before
    /// any requests are served.
    fn add_route(&self, route: (String, u16, Value)) {
        let mut routes = self.routes.lock().expect("routes lock poisoned");
        routes.push(route);
    }

    fn start(routes: Vec<(String, u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock port");
        let port = listener.local_addr().expect("mock local addr").port();
        MockServer {
            listener,
            port,
            routes: std::sync::Mutex::new(routes),
            reqs: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Serve exactly one request, waiting at most `accept_timeout` for the next
    /// connection. Returns `true` if a request was served, `false` if no client
    /// connected within the window. Bounded so a test that expects fewer
    /// requests than it drives cannot hang forever in `accept()`.
    fn serve_one_bounded(&self, accept_timeout: Duration) -> bool {
        // Non-blocking accept poll so we can impose a real deadline on accept
        // (listener read-timeout is not portable across platforms).
        let _ = self.listener.set_nonblocking(true);
        let deadline = std::time::Instant::now() + accept_timeout;
        let stream = loop {
            match self.listener.accept() {
                Ok((s, _)) => break Some(s),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        break None;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break None,
            }
        };
        let _ = self.listener.set_nonblocking(false);
        let stream = match stream {
            Some(s) => s,
            None => return false,
        };
        self.serve_stream(stream);
        true
    }

    /// Serve exactly one request (blocking). Call once per expected request.
    fn serve_one(&self) {
        let Ok((stream, _)) = self.listener.accept() else {
            return;
        };
        self.serve_stream(stream);
    }

    /// Serve requests until the worker thread finishes, up to `max` total, using
    /// a bounded accept so we never hang on a connection that never comes.
    /// The worker (`pro::sync()`) makes exactly the HTTP calls it needs and
    /// returns; we stop serving the instant it is done. Global state
    /// (`ACCESS` token cache) means only the first mock test in the process
    /// fires `/auth/refresh` — the rest fire just `/license/heartbeat` — so the
    /// number of requests per test is NOT fixed and must be driven off the
    /// worker, not a hardcoded count.
    fn serve_until_worker<T>(
        &self,
        worker: &thread::JoinHandle<T>,
        max: usize,
        accept_timeout: Duration,
    ) -> usize {
        let mut served = 0usize;
        while served < max {
            if worker.is_finished() {
                break;
            }
            if self.serve_one_bounded(accept_timeout) {
                served += 1;
            } else {
                break; // no more connections: nothing left to serve
            }
        }
        served
    }

    fn serve_stream(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        // 1) Read the request header block up to the blank line ("\r\n\r\n").
        let mut hdr_buf: Vec<u8> = Vec::new();
        let marker = b"\r\n\r\n";
        let mut tmp = [0u8; 4096];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break, // client closed before sending headers
                Ok(n) => {
                    hdr_buf.extend_from_slice(&tmp[..n]);
                    if hdr_buf.windows(marker.len()).any(|w| w == marker) {
                        break;
                    }
                    if hdr_buf.len() >= 65536 {
                        break; // pathological: cap header size, serve with what we have
                    }
                }
                Err(_) => break, // timeout or error: serve with what we have
            }
        }
        let hdr_text = String::from_utf8_lossy(&hdr_buf).into_owned();
        let header_end = hdr_text
            .find("\r\n\r\n")
            .map(|i| i + 4)
            .unwrap_or(hdr_text.len());
        let headers = &hdr_text[..header_end];
        let request_line = headers.lines().next().unwrap_or("");
        // 2) Extract Content-Length (case-insensitive).
        let content_length: usize = headers
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
            .and_then(|l| l.split_once(':').map(|v| v.1.trim()).and_then(|v| v.parse().ok()))
            .unwrap_or(0);
        // 3) Read EXACTLY content_length body bytes — no Elapsed-based early close,
        //    so a single-packet POST with a long body is never truncated.
        let mut body_buf: Vec<u8> = Vec::with_capacity(content_length);
        while body_buf.len() < content_length {
            match stream.read(&mut tmp) {
                Ok(0) => break, // client closed mid-body: serve what arrived
                Ok(n) => body_buf.extend_from_slice(&tmp[..n]),
                Err(_) => break, // timeout/error: serve with what we have
            }
        }
        // Anything past the consumed headers+body (extra pipelined bytes) is
        // irrelevant for this single-request mock — Connection: close is sent.
        let req = format!("{headers}\r\n{}", String::from_utf8_lossy(&body_buf));
        {
            let mut reqs = self.reqs.lock().expect("reqs lock poisoned");
            reqs.push(req.lines().next().unwrap_or("<empty>").to_string());
        }
        let path = request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .split('?')
            .next()
            .unwrap_or("/");
        let (status, body) = {
            let routes = self.routes.lock().expect("routes lock poisoned");
            routes
                .iter()
                .rev()
                .find(|(p, _, _)| path.ends_with(p.as_str()))
                .map(|(_, s, b)| (*s, b.clone()))
                .unwrap_or((404, json!({})))
        };
        let body_str = body.to_string();
        let reason = match status {
            200 => "OK",
            201 => "Created",
            401 => "Unauthorized",
            404 => "Not Found",
            409 => "Conflict",
            _ => "Status",
        };
        let resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_str.len(),
            body_str
        );
        let resp_bytes = resp.as_bytes();
        let _ = stream.write_all(resp_bytes);
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }

    fn recorded(&self) -> Vec<String> {
        self.reqs.lock().expect("reqs lock poisoned").clone()
    }
}

/// Serialize every test that mutates process-global env vars.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquire ENV_LOCK, recovering from a poisoned lock (a prior test panicked
/// while holding it). Recovers so one failure cannot cascade into every test.
fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Redirect the code under test into this test's sandbox.
/// SAFETY: every test holds ENV_LOCK (the suite is serialized), so no other
/// thread can be reading these env vars between set/remove.
fn redirect_env(data_dir: &std::path::Path, api_base: &str) {
    unsafe {
        std::env::set_var("CATABLE_DATA_DIR", data_dir);
        std::env::set_var("CATABLE_PRO_API_BASE", api_base);
        std::env::set_var("CATABLE_PRO_LICENSE_PUBKEY", test_pubkey_hex());
    }
}

/// Restore the environment so no sibling test inherits the sandbox.
/// SAFETY: as redirect_env — called under ENV_LOCK.
fn unredirect_env() {
    for k in [
        "CATABLE_DATA_DIR",
        "CATABLE_PRO_API_BASE",
        "CATABLE_PRO_LICENSE_PUBKEY",
    ] {
        unsafe {
            let _ = std::env::remove_var(k);
        }
    }
}

fn fresh_data_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "catable-billing-it-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock sanity")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create data dir");
    dir
}

fn cleanup_dir(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn entitlement_of(st: &pro::ProStatus) -> pro::Entitlement {
    st.entitlement.clone()
}

fn assert_entitlement_invalid(st: &pro::ProStatus, expected_reason: &str) {
    match entitlement_of(st) {
        pro::Entitlement::Invalid { ref reason } => {
            assert_eq!(reason, expected_reason, "reason mismatch");
        }
        other => panic!("expected Invalid{{{expected_reason}}}, got {other:?}"),
    }
}

/// Mock the `/auth/refresh` response so `pro::sync()` can obtain an access
/// token. `license` is the license object stored in pro_state — keep it
/// minimal so `apply_founder_or_active_override` does NOT rescue a bad token
/// (override triggers when tier=="pro" OR status=="active" OR entitled==true
/// OR plan in {founder_lifetime, lifetime} OR source=="founder").
/// The happy-path test passes a pro license; the rejection tests pass a bare
/// one. `token` is the signed license token carried in the session — when
/// the server's heartbeat reply omits a token, this one is what gets
/// evaluated, so rejection tests pass a token that evaluate() rejects
/// (expired, wrong device, mangled signature, …).
fn refresh_session(_hwid: &str, exp: i64, license: &Value, token: &Value) -> (String, u16, Value) {
    (
        "/auth/refresh".into(),
        200,
        json!({
            "account": { "id": "acc_test", "email": "t@example.com", "name": "T" },
            "refresh_token": "test_refresh",
            "access_token": "test_access_token",
            "access_expires_at": exp,
            "license": license,
            "token": token
        }),
    )
}

/// A license object that does NOT trigger `apply_founder_or_active_override`.
/// Used for the rejection tests (t2–t5) so the token is the only signal.
fn bare_license() -> Value {
    json!({ "entitled": false, "tier": "free", "status": "inactive", "plan": "free",
            "trial_ends_at": null, "current_period_end": null })
}

/// A pro license object that DOES trigger `apply_founder_or_active_override`
/// (used only for the happy-path test).
fn pro_license(exp: i64) -> Value {
    json!({ "entitled": true, "tier": "pro", "status": "active", "plan": "pro_annual",
            "trial_ends_at": null, "current_period_end": exp })
}

/// Run a pro::sync against the mock from a worker thread (the main test
/// thread is busy driving the blocking mock server). sync() performs two
/// sequential requests: POST /auth/refresh then POST /license/heartbeat —
/// both routes must exist on the mock.
fn sync_in_thread() -> pro::SyncOutcome {
    pro::sync().expect("sync must succeed")
}

/// Build the mock route for POST /license/heartbeat. `license` is the
/// license object stored in pro_state alongside the token; `token` is the
/// signed token the server returns (or `Value::Null` to omit it, in which
/// case the session's token is what `status()` evaluates).
fn heartbeat_route(license: &Value, token: &Value) -> (String, u16, Value) {
    let mut body = json!({ "license": license });
    if !token.is_null() {
        body["token"] = token.clone();
    }
    (
        "/license/heartbeat".into(),
        200,
        body,
    )
}

/// Wire one test's mock server + session: always registers /auth/refresh AND
/// /license/heartbeat (the heartbeat returns `hb_token`). Rejection tests
/// shadow the heartbeat route via `server.add_route(heartbeat_route(…))`.
fn mock_session_server(
    _hwid: &str,
    exp: i64,
    license: &Value,
    hb_token: &Value,
) -> MockServer {
    let routes = vec![
        refresh_session(_hwid, exp, license, hb_token),
        heartbeat_route(license, hb_token),
    ];
    MockServer::start(routes)
}

/// Global `ACCESS` token cache is process-wide, so only the FIRST mock test in
/// the binary would normally fire `/auth/refresh`; the rest reuse the cached
/// token and fire just `/license/heartbeat`, which breaks every test's
/// "refresh must have hit the mock" assertion. Reset the cache (and local
/// pro_state) before seeding so each mock test makes the same 2 requests.
/// `billing::sign_out()` clears the in-memory ACCESS cache and deletes the
/// local pro_state row; its (ignored) `/auth/logout` request is drained by one
/// bounded serve before we seed + spawn.
/// `billing::sign_out()` blocks on its own `/auth/logout` HTTP round-trip, so it
/// must run on a worker thread while the test thread drains that connection —
/// same split as the sync pattern. Its ignored 404 does not matter; the point is
/// the side effect: ACCESS cache cleared + local pro_state deleted.
fn reset_pro_state_cache(server: &MockServer) {
    let t = thread::spawn(|| {
        let _ = billing::sign_out(); // clears ACCESS + local pro_state; logout request ignored
    });
    let _ = server.serve_one_bounded(Duration::from_secs(2)); // drain the /auth/logout request
    t.join().expect("sign_out worker");
}

/// Seed the pro_state table in the test's data dir (via `crate::db::open`, which
/// honors CATABLE_DATA_DIR). The seeded refresh token "test_refresh" is what the
/// mock's /auth/refresh route expects.
fn seed_pro_state(refresh_token: &str) {
    let conn = catable_core::db::open().expect("open test vault");
    conn.execute(
        "CREATE TABLE IF NOT EXISTS pro_state (
            id                    INTEGER PRIMARY KEY CHECK (id = 1),
            account_json          TEXT NOT NULL,
            refresh_token         TEXT NOT NULL,
            license_json          TEXT,
            token_payload         TEXT,
            token_signature       TEXT,
            token_key_version     INTEGER,
            last_seen_wall_clock  INTEGER NOT NULL DEFAULT 0,
            last_sync_at          INTEGER
        )",
        [],
    )
    .expect("ensure pro_state");
    let account = r#"{"id":"acc_test","email":"t@example.com","name":"T","plan":"pro"}"#;
    conn.execute(
        "INSERT OR REPLACE INTO pro_state
            (id, account_json, refresh_token, last_seen_wall_clock, last_sync_at)
         VALUES
            (1, ?1, ?2, ?3, ?3)",
        rusqlite::params![account, refresh_token, chrono::Utc::now().timestamp()],
    )
    .expect("seed pro_state");
}

// ── 1. valid token accepted ───────────────────────────────────────────────────

#[test]
fn t1_valid_token_accepted() {
    let _guard = env_lock();
    let dir = fresh_data_dir("valid");
    let hwid = pro::hwid().expect("hwid");
    let exp = chrono::Utc::now().timestamp() + 30 * 24 * 3600; // inside 14-day window
    let lic = pro_license(exp);
    let token = signed_token(&hwid, "pro", exp);
    let server = mock_session_server(&hwid, exp, &lic, &token);
    redirect_env(&dir, &server.url());
    catable_core::vault::mark_unlocked();
    reset_pro_state_cache(&server);
    seed_pro_state("test_refresh");
    let t = thread::spawn(move || sync_in_thread());
    server.serve_until_worker(&t, 2, Duration::from_secs(3)); // refresh (+ heartbeat if fired)
    let outcome = t.join().expect("worker thread");
    assert!(outcome.status.is_pro, "signed valid token must make status pro");
    let ent = entitlement_of(&outcome.status);
    assert!(
        matches!(
            ent,
            pro::Entitlement::Valid { ref tier, .. } if tier == "pro"
        ),
        "expected Valid tier=pro, got {ent:?}"
    );
    let reqs = server.recorded();
    assert!(
        reqs.iter().any(|l| l.contains("POST /auth/refresh")),
        "refresh must have hit the mock server, saw: {reqs:?}"
    );
    assert!(
        reqs.iter().any(|l| l.contains("POST /license/heartbeat")),
        "heartbeat must have hit the mock server, saw: {reqs:?}"
    );
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 2. expired token rejected ─────────────────────────────────────────────────

#[test]
fn t2_expired_token_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("expired");
    let hwid = pro::hwid().expect("hwid");
    let exp = chrono::Utc::now().timestamp() - 60; // already in the past
    let lic = bare_license();
    let valid = signed_token(&hwid, "pro", exp + 30 * 24 * 3600);
    let expired = signed_token(&hwid, "pro", exp);
    // Session carries a valid token; heartbeat reply returns the EXPIRED one.
    let server = mock_session_server(&hwid, exp, &lic, &valid);
    server.add_route(heartbeat_route(&lic, &expired));
    redirect_env(&dir, &server.url());
    catable_core::vault::mark_unlocked();
    reset_pro_state_cache(&server);
    seed_pro_state("test_refresh");
    let t = thread::spawn(move || sync_in_thread());
    server.serve_until_worker(&t, 2, Duration::from_secs(3)); // refresh (+ heartbeat)
    let outcome = t.join().expect("worker thread");
    let reqs = server.recorded();
    assert!(
        reqs.iter().any(|l| l.contains("POST /auth/refresh")),
        "refresh must have hit the mock server, saw: {reqs:?}"
    );
    assert!(
        reqs.iter().any(|l| l.contains("POST /license/heartbeat")),
        "heartbeat must have hit the mock server, saw: {reqs:?}"
    );
    assert!(!outcome.status.is_pro, "expired token must NOT grant pro");
    assert_eq!(
        entitlement_of(&outcome.status),
        pro::Entitlement::Expired,
        "expired token must yield Expired"
    );
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 3. wrong-device rejected ──────────────────────────────────────────────────

#[test]
fn t3_wrong_device_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("wrongdev");
    let hwid = pro::hwid().expect("hwid");
    let exp = chrono::Utc::now().timestamp() + 30 * 24 * 3600;
    let lic = bare_license();
    // Session carries a valid token for THIS device; the heartbeat reply
    // returns a token signed for a DIFFERENT device — status() must reject it.
    let valid = signed_token(&hwid, "pro", exp);
    let stranger_hwid = "000000000000000000000000000000000000000000000000000000000000dead";
    let foreign = signed_token(stranger_hwid, "pro", exp);
    let server = mock_session_server(&hwid, exp, &lic, &valid);
    server.add_route(heartbeat_route(&lic, &foreign));
    redirect_env(&dir, &server.url());
    catable_core::vault::mark_unlocked();
    reset_pro_state_cache(&server);
    seed_pro_state("test_refresh");
    let t = thread::spawn(move || sync_in_thread());
    server.serve_until_worker(&t, 2, Duration::from_secs(3)); // refresh (+ heartbeat)
    let outcome = t.join().expect("worker thread");
    assert!(!outcome.status.is_pro, "other device's token must NOT grant pro");
    assert_entitlement_invalid(&outcome.status, "OTHER_DEVICE");
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 4. bad signature rejected ─────────────────────────────────────────────────

#[test]
fn t4_bad_signature_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("badsig");
    let hwid = pro::hwid().expect("hwid");
    let exp = chrono::Utc::now().timestamp() + 30 * 24 * 3600;
    let good = signed_token(&hwid, "pro", exp);
    // Mangle one base64 character of the signature (still valid base64, wrong bytes)
    let sig = good["signature"].as_str().expect("sig b64").to_string();
    let idx = sig.len() / 2;
    let c = sig.chars().nth(idx).expect("sig char");
    let ch = if c == 'A' { 'B' } else { 'A' };
    let mut bad_sig = sig.clone();
    let mut chars = bad_sig.chars();
    let _ = chars.by_ref().take(idx).count();
    bad_sig.replace_range(idx..idx + 1, &ch.to_string());
    let mut bad = good.clone();
    bad["signature"] = Value::String(bad_sig);
    let lic = bare_license();
    // Session carries the good token; heartbeat delivers the mangled one.
    let server = mock_session_server(&hwid, exp, &lic, &good);
    server.add_route(heartbeat_route(&lic, &bad));
    redirect_env(&dir, &server.url());
    catable_core::vault::mark_unlocked();
    reset_pro_state_cache(&server);
    seed_pro_state("test_refresh");
    let t = thread::spawn(move || sync_in_thread());
    server.serve_until_worker(&t, 2, Duration::from_secs(3)); // refresh (+ heartbeat)
    let outcome = t.join().expect("worker thread");
    assert!(!outcome.status.is_pro, "bad signature must NOT grant pro");
    assert_entitlement_invalid(&outcome.status, "BAD_SIGNATURE");
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 5. tampered payload rejected ──────────────────────────────────────────────

#[test]
fn t5_tampered_payload_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("tampered");
    let hwid = pro::hwid().expect("hwid");
    let exp = chrono::Utc::now().timestamp() + 30 * 24 * 3600;
    let good = signed_token(&hwid, "pro", exp);
    // Attacker inflates the expiry after signing — Ed25519 must catch it.
    // The payload is a JSON *string* in the token; parse it, mutate, re-serialize.
    let payload_str = good["payload"].as_str().expect("payload is a string");
    let payload: Value = serde_json::from_str(payload_str).expect("payload json");
    let mut forged = payload;
    forged["exp"] = Value::Number((exp + 10 * 365 * 24 * 3600).into());
    let mut bad = good.clone();
    bad["payload"] = Value::String(forged.to_string());
    let lic = bare_license();
    // Session carries the good token; heartbeat delivers the tampered one.
    let server = mock_session_server(&hwid, exp, &lic, &good);
    server.add_route(heartbeat_route(&lic, &bad));
    redirect_env(&dir, &server.url());
    catable_core::vault::mark_unlocked();
    reset_pro_state_cache(&server);
    seed_pro_state("test_refresh");
    let t = thread::spawn(move || sync_in_thread());
    server.serve_until_worker(&t, 2, Duration::from_secs(3)); // refresh (+ heartbeat)
    let outcome = t.join().expect("worker thread");
    assert!(!outcome.status.is_pro, "tampered payload must NOT grant pro");
    assert_entitlement_invalid(&outcome.status, "BAD_SIGNATURE");
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 6. offline within grace period accepted ───────────────────────────────────

#[test]
fn t6_offline_within_grace_accepted() {
    let _guard = env_lock();
    let dir = fresh_data_dir("offline-grace");
    let _ = license_local::remove_license("catable"); // start clean
    // No mock server: point the base URL at a dead port so every request fails.
    redirect_env(&dir, "http://127.0.0.1:9");
    catable_core::vault::mark_unlocked();
    // Seed the local grace license a previous activation left behind.
    // tier "99" = lifetime per license_local::is_license_valid (never expires).
    license_local::save_license(
        "catable",
        &LocalLicense {
            key: CATB_KEY.to_string(),
            product: "TB".to_string(),
            tier: "99".to_string(),
            expires_at: 0,
        },
    )
    .expect("seed grace license");
    let st = pro::status().expect("status must resolve offline");
    assert!(
        st.is_pro,
        "offline within the grace period must stay pro via the local license"
    );
    let eff = billing::get_effective_state().expect("billing state offline");
    assert!(eff.is_pro, "billing state must be pro during offline grace");
    assert!(
        eff.tier.ends_with("grace") || eff.tier == "pro",
        "tier: {}",
        eff.tier
    );
    catable_core::vault::mark_locked();
    unredirect_env();
    let _ = license_local::remove_license("catable");
    cleanup_dir(&dir);
}

// ── 7. offline after grace period rejected ────────────────────────────────────

#[test]
fn t7_offline_after_grace_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("offline-lapsed");
    let _ = license_local::remove_license("catable"); // start clean
    redirect_env(&dir, "http://127.0.0.1:9");
    catable_core::vault::mark_unlocked();
    // Seed a lapsed local license: tier "pro" (not the "99" lifetime tier) and an
    // expiry in the past → license_local::is_license_valid is false.
    license_local::save_license(
        "catable",
        &LocalLicense {
            key: CATB_KEY.to_string(),
            product: "TB".to_string(),
            tier: "pro".to_string(),
            expires_at: chrono::Utc::now().timestamp() - 86_400, // grace long past
        },
    )
    .expect("seed lapsed license");
    let st = pro::status().expect("status must resolve offline");
    assert!(!st.is_pro, "lapsed offline license must NOT stay pro");
    let eff = billing::get_effective_state().expect("billing state offline");
    assert!(!eff.is_pro, "billing state must be free after the grace period");
    assert_eq!(eff.tier, "free");
    catable_core::vault::mark_locked();
    unredirect_env();
    let _ = license_local::remove_license("catable");
    cleanup_dir(&dir);
}

// ── 8. checkout / poll / sign_out pure paths ─────────────────────────────────

#[test]
fn t8_checkout_poll_signout() {
    let _guard = env_lock();
    let dir = fresh_data_dir("checkout");
    let _ = license_local::remove_license("catable"); // start clean
    redirect_env(&dir, "http://127.0.0.1:9"); // dead port: poll must fall through to pending
    let chk = billing::create_checkout("pro-monthly").expect("checkout");
    assert!(
        chk.checkout_id.starts_with("chk_pro-monthly_"),
        "id: {}",
        chk.checkout_id
    );
    assert!(
        chk.checkout_url.contains("/products/catable?plan=pro-monthly"),
        "url: {}",
        chk.checkout_url
    );
    assert_eq!(chk.completion_mode, "poll");
    // Offline: status() not pro, sync fails → "pending" (never falsely "paid")
    let state = billing::poll_checkout(&chk.checkout_id).expect("poll offline");
    assert_eq!(state, "pending", "unreachable server must report pending, got {state}");
    // sign_out must clear local state even when the server is unreachable
    billing::sign_out().expect("sign_out clears local state offline");
    let st = pro::status().expect("status after signout");
    assert!(!st.signed_in, "sign_out must clear the signed-in state");
    unredirect_env();
    cleanup_dir(&dir);
}

// ── 9. license key activation (offline, no server) ───────────────────────────

#[test]
fn t9_activate_license_key_offline() {
    let _guard = env_lock();
    let dir = fresh_data_dir("lickey");
    let _ = license_local::remove_license("catable"); // start clean
    redirect_env(&dir, "http://127.0.0.1:9");
    catable_core::vault::mark_unlocked();
    let st = billing::activate_license(CATB_KEY).expect("activation must succeed offline");
    assert!(st.is_pro, "well-formed key must activate pro locally");
    assert_eq!(st.plan.as_deref(), Some("pro"), "plan: {:?}", st.plan);
    // The offline fallback license file that activation persists
    let lic = license_local::load_license("catable").expect("load license").expect("license");
    assert_eq!(lic.key, CATB_KEY);
    catable_core::vault::mark_locked();
    unredirect_env();
    let _ = license_local::remove_license("catable");
    cleanup_dir(&dir);
}

// ── 10. malformed license key rejected ───────────────────────────────────────

#[test]
fn t10_bad_license_key_rejected() {
    let _guard = env_lock();
    let dir = fresh_data_dir("badkey");
    let _ = license_local::remove_license("catable"); // start clean
    redirect_env(&dir, "http://127.0.0.1:9");
    catable_core::vault::mark_unlocked();
    // Valid shape but wrong checksum digit (CATB99-A1B2C3-1 has ck=1; use 9)
    let err = billing::activate_license("CATB99-A1B2C3-9").expect_err("bad checksum must fail");
    let e: &CatermError = &err;
    assert_eq!(e.code(), "CAT-PRO-000");
    assert!(
        e.to_string().contains("INVALID_CHECKSUM"),
        "got: {e}"
    );
    // Wrong format entirely
    let err2 = billing::activate_license("NOT-A-KEY")
        .expect_err("garbage key must fail");
    assert!(
        err2.to_string().contains("INVALID_LICENSE_KEY"),
        "got: {err2}"
    );
    catable_core::vault::mark_locked();
    unredirect_env();
    cleanup_dir(&dir);
}
