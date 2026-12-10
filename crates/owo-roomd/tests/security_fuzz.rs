//! Tier 4 Pre-Release Adversarial Security Fuzzing (`[ROOM-15]` + `[ROOM-13]`) for Phase 1–3.
//!
//! Validates all Phase 1–3 threat classes:
//! - **Class 1:** Token brute-force, HTTP `429` rate limiting, constant-time token comparison,
//!   and zero secret leaks in logs / `Debug` / `Display` / HTTP / WS / `apr_<hex>.json`.
//! - **Class 2:** 200-peer knocking lobby flood & bounded memory/slot enforcement
//!   (`MAX_LOBBY_WAITERS = 16`, `MAX_CONCURRENT_SOCKETS = 32`, `MAX_TRACKED_IPS = 4096`).
//! - **Class 3:** Raw WSS `watch`-mode stdin injection & `upgrade_to_drive` spoofing
//!   (`0` bytes reach PTY master fd, WS close `1008` after 3 violations).
//! - **Class 4:** Unauthorized `session_id` probing matrix (existing ungranted, nonexistent,
//!   boundary `0`/`u64::MAX`/negative/non-numeric -> byte-identical HTTP `403 Forbidden`).
//! - **Class 5:** `Host` / `Origin` / open-redirect / CSWSH header injection rejected fail-closed.
//! - **Pillar 5 & `#fragment` Checks:** Approval replay, approval payload/token tampering,
//!   anti-self-approval, TTL expiry, and `#fragment` secret leak checks.
//!
//! Reproduce any failure deterministically with:
//! `OWO_FUZZ_SEED=0x<hex> cargo test -p owo-roomd --test security_fuzz <test> -- --nocapture`

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU64;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::{SinkExt, StreamExt};
use owo_ctl::PeerAuthPolicy;
use owo_room_core::approval::{
    ACTION_ADMIT_PEER, AdmitApprovalStore, AdmitPeerPayload, ApprovalCardMetadata, ApprovalError,
    ApprovalId, ApprovalToken, DEFAULT_APPROVAL_TTL, canonicalize_json,
};
use owo_room_core::config::IngressMode;
use owo_room_core::peer::{DisplayName, MAX_LOBBY_WAITERS, PeerId, SessionToken};
use owo_room_core::token::{
    CapabilityToken, INVITE_URL_PREFIX, InvitePayload, REDACTED, RoomId, decode_invite_url,
    encode_invite_url, validate_https_origin,
};
use owo_room_ingress::custom_url::validate_custom_url;
use owo_room_server::listener::{RoomServer, StartRoomParams};
use owo_room_server::rate_limit::{
    MAX_CONCURRENT_SOCKETS, MAX_TRACKED_IPS, RateLimitConfig, RateLimiter,
};
use owo_room_server::signaling::{
    ClientMessage, PeerSink, ServerMessage, WS_CLOSE_CAPACITY, WS_CLOSE_UNAUTHORIZED,
};
use owo_roomd::kill_switch::KillSwitch;
use owo_roomd::pty_bridge::{
    PEER_ID_HEADER, PtyBridgeState, UNIFORM_FORBIDDEN_BODY, WS_CLOSE_POLICY_VIOLATION,
    build_pty_router,
};
use owo_roomd::pty_grants::{PtyGrantRequest, PtyGrantStore, PtyMode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio_tungstenite::tungstenite::Message as ClientMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

const DEFAULT_FUZZ_SEED: u64 = 0x524F_4F4D_3135_0001;
static FUZZ_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
struct FuzzRng {
    seed: u64,
    state: u64,
}

impl FuzzRng {
    fn from_env() -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let seed = match std::env::var("OWO_FUZZ_SEED") {
            Ok(raw) => {
                let s = raw.trim();
                let parsed =
                    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                        u64::from_str_radix(hex, 16)
                    } else {
                        s.parse::<u64>()
                    };
                parsed.map_err(|e| format!("invalid OWO_FUZZ_SEED={s:?}: {e}"))?
            }
            Err(_) => DEFAULT_FUZZ_SEED,
        };
        let initial = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Ok(Self {
            seed,
            state: initial,
        })
    }

    fn seed(&self) -> u64 {
        self.seed
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn next_bytes_16(&mut self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.next_u64().to_le_bytes());
        out[8..].copy_from_slice(&self.next_u64().to_le_bytes());
        out
    }

    fn next_bytes_32(&mut self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for chunk in out.as_chunks_mut::<8>().0 {
            chunk.copy_from_slice(&self.next_u64().to_le_bytes());
        }
        out
    }
}

fn repro(seed: u64, test_name: &str, detail: &str) -> String {
    format!(
        "{detail} [seed=0x{seed:016x}; repro: OWO_FUZZ_SEED=0x{seed:016x} cargo test -p owo-roomd --test security_fuzz {test_name} -- --nocapture]"
    )
}

struct FuzzTempDir(PathBuf);

impl FuzzTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = FUZZ_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("fz-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&base)?;
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700))?;
        Ok(Self(base))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for FuzzTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct RawHttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    raw_head: String,
    body: String,
}

async fn send_raw_http(
    addr: SocketAddr,
    raw_request: &str,
) -> Result<RawHttpResponse, Box<dyn std::error::Error + Send + Sync>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(raw_request.as_bytes()).await?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match tokio::time::timeout(Duration::from_millis(500), stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") && raw_request.contains("Upgrade:") {
                    break;
                }
            }
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => {
                if !buf.is_empty() {
                    break;
                }
                return Err("timed out waiting for raw HTTP response".into());
            }
        }
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return Err(format!("malformed HTTP response: {text:?}").into());
    };
    let mut lines = head.lines();
    let status_line = lines.next().ok_or("missing HTTP status line")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or("missing HTTP status code")?
        .parse()?;
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    Ok(RawHttpResponse {
        status,
        headers,
        raw_head: head.to_owned(),
        body: body.to_owned(),
    })
}

// ============================================================================
// Class 1: Token Brute-Force, HTTP 429 Rate Limiting, Constant-Time Comparison,
//          and Zero Secret Leaks
// ============================================================================

#[tokio::test]
async fn fuzz_class1_token_bruteforce_429_constant_time_and_zero_secret_leaks() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_class1_token_bruteforce_429_constant_time_and_zero_secret_leaks";

    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server
        .start(StartRoomParams::loopback(4, IngressMode::Funnel, origin))
        .await?;

    let session = server.session().ok_or("missing active session")?;
    let active_room_id = session.room_id();
    let cap_token = session.secrets().capability_token().clone();
    let cap_encoded = cap_token.encode();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host seat token")?
        .clone();
    let host_encoded = host_token.encode();

    // 1A. Brute-force /r/<random-id> from one IP triggers 404 then HTTP 429 + Retry-After.
    let mut saw_404 = 0usize;
    let mut saw_429 = 0usize;
    for i in 0..12usize {
        let guess_id = RoomId::from_bytes(rng.next_bytes_16()).encode();
        let req = format!(
            "GET /r/{guess_id} HTTP/1.1\r\nHost: {addr}\r\nX-Forwarded-For: 198.51.100.77\r\nConnection: close\r\n\r\n"
        );
        let resp = send_raw_http(addr, &req).await?;
        assert!(
            !resp.body.contains(cap_encoded.as_str())
                && !resp.raw_head.contains(cap_encoded.as_str())
                && !resp.body.contains(host_encoded.as_str()),
            "{}",
            repro(
                seed,
                test_name,
                "secret token leaked in HTTP brute-force response"
            )
        );
        match resp.status {
            404 => saw_404 += 1,
            429 => {
                assert!(
                    resp.headers.contains_key("retry-after"),
                    "{}",
                    repro(
                        seed,
                        test_name,
                        &format!("429 at attempt {i} missing Retry-After")
                    )
                );
                saw_429 += 1;
            }
            other => {
                return Err(repro(
                    seed,
                    test_name,
                    &format!("unexpected HTTP status {other} during brute-force attempt {i}"),
                )
                .into());
            }
        }
    }
    assert_eq!(
        saw_404,
        5,
        "{}",
        repro(seed, test_name, "expected burst=5 404s")
    );
    assert_eq!(
        saw_429,
        7,
        "{}",
        repro(seed, test_name, "expected 7 rate-limited 429s")
    );

    // 1B. Brute-force WebSocket Knock with wrong capability tokens closes with 4001 and zero staged cards.
    let hub = server.signaling().ok_or("missing signaling hub")?.clone();
    for attempt in 0..16usize {
        let wrong_cap = CapabilityToken::from_bytes(rng.next_bytes_32()).encode();
        let ip = format!("203.0.113.{}", 10 + attempt);
        let mut req = format!("ws://{addr}/ws").into_client_request()?;
        req.headers_mut()
            .insert("Origin", HeaderValue::from_str(origin)?);
        req.headers_mut()
            .insert("X-Forwarded-For", HeaderValue::from_str(&ip)?);
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
        ws.send(ClientMsg::Text(
            format!(
                r#"{{"type":"knock","capability_token":"{}","display_name":"Brute{attempt}"}}"#,
                wrong_cap.as_str()
            )
            .into(),
        ))
        .await?;
        let mut got_4001 = false;
        while let Ok(Some(Ok(frame))) =
            tokio::time::timeout(Duration::from_secs(2), ws.next()).await
        {
            if let ClientMsg::Close(Some(cf)) = frame
                && u16::from(cf.code) == WS_CLOSE_UNAUTHORIZED
            {
                got_4001 = true;
                break;
            }
        }
        assert!(
            got_4001,
            "{}",
            repro(
                seed,
                test_name,
                &format!("brute-force knock {attempt} did not close 4001")
            )
        );
    }
    assert_eq!(
        hub.total_staged_approvals(),
        0,
        "{}",
        repro(
            seed,
            test_name,
            "invalid knocks must never allocate Pillar 5 approval cards"
        )
    );

    // 1C. Constant-time comparison rejects every single-bit flip across all 32 bytes.
    let raw_cap = *cap_token.as_bytes();
    for byte_idx in 0..32usize {
        let mut flipped = raw_cap;
        flipped[byte_idx] ^= 1u8 << (rng.range(8));
        let candidate = CapabilityToken::from_bytes(flipped);
        assert!(
            !cap_token.verify(&candidate) && cap_token != candidate,
            "{}",
            repro(
                seed,
                test_name,
                &format!("single-bit flip at byte {byte_idx} verified")
            )
        );
    }
    let mut flipped_id = *active_room_id.as_bytes();
    flipped_id[rng.range(16)] ^= 0x01;
    assert!(
        active_room_id != RoomId::from_bytes(flipped_id),
        "{}",
        repro(seed, test_name, "flipped RoomId matched ct_eq")
    );

    // 1D. Zero secret leaks in Debug / Display across all secret types.
    let sess_token = SessionToken::from_bytes(rng.next_bytes_32());
    let sess_encoded = sess_token.encode();
    let msg_knock = ClientMessage::Knock {
        capability_token: cap_encoded.as_str().to_owned(),
        display_name: "Audit".to_owned(),
    };
    let msg_admit = ServerMessage::Admitted {
        peer_id: PeerId::from_bytes(rng.next_bytes_16()),
        session_token: sess_encoded.as_str().to_owned(),
        ice_servers: Vec::new(),
        peers: Vec::new(),
    };
    for (label, rendered) in [
        ("CapabilityToken Debug", format!("{cap_token:?}")),
        ("CapabilityToken Display", format!("{cap_token}")),
        ("HostSeatToken Debug", format!("{host_token:?}")),
        ("SessionToken Debug", format!("{sess_token:?}")),
        ("RoomSecrets Debug", format!("{:?}", session.secrets())),
        ("ClientMessage::Knock Debug", format!("{msg_knock:?}")),
        ("ServerMessage::Admitted Debug", format!("{msg_admit:?}")),
    ] {
        assert!(
            rendered.contains(REDACTED),
            "{}",
            repro(seed, test_name, &format!("{label} missing [REDACTED]"))
        );
        assert!(
            !rendered.contains(cap_encoded.as_str())
                && !rendered.contains(host_encoded.as_str())
                && !rendered.contains(sess_encoded.as_str()),
            "{}",
            repro(
                seed,
                test_name,
                &format!("{label} leaked raw secret material")
            )
        );
    }

    // 1E. High-cardinality IP flood stays strictly bounded by MAX_TRACKED_IPS (4096).
    let limiter = RateLimiter::new();
    let t0 = Instant::now();
    for i in 0..(MAX_TRACKED_IPS + 2_000) {
        let b = (i as u32).to_be_bytes();
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, b[2], b[3]));
        let _ = limiter.check_at(ip, t0);
    }
    assert!(
        limiter.tracked_ips() <= MAX_TRACKED_IPS,
        "{}",
        repro(seed, test_name, "rate limiter LRU exceeded MAX_TRACKED_IPS")
    );

    server.stop().await?;
    Ok(())
}

// ============================================================================
// Class 2: 200-Peer Knocking Lobby Flood & Bounded Memory / Slot Enforcement
// ============================================================================

#[tokio::test]
async fn fuzz_class2_200_peer_knocking_lobby_flood_bounded_slots() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_class2_200_peer_knocking_lobby_flood_bounded_slots";

    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let mut params = StartRoomParams::loopback(5, IngressMode::Serve, origin);
    params.rate_limit = RateLimitConfig {
        requests_per_window: 1_000,
        window: Duration::from_secs(60),
        burst: 1_000,
        max_tracked_ips: MAX_TRACKED_IPS,
    };
    params.max_concurrent_sockets = MAX_CONCURRENT_SOCKETS;
    let addr = server.start(params).await?;

    let hub = server.signaling().ok_or("missing signaling hub")?.clone();
    let cap_token = server
        .session()
        .ok_or("missing session")?
        .secrets()
        .capability_token()
        .encode();

    // 2A. Drive 200 knocking peers directly into SignalingHub (mix of 100 valid + 100 invalid tokens).
    let mut held_receivers = Vec::new();
    let mut capacity_closes = 0usize;
    let mut unauth_closes = 0usize;
    let now = Instant::now();

    for i in 0..200usize {
        let (sink, mut data_rx, mut close_rx) = PeerSink::channel();
        let mut peer_slot = None;
        let is_valid = i % 2 == 0;
        let token = if is_valid {
            cap_token.as_str().to_owned()
        } else {
            CapabilityToken::from_bytes(rng.next_bytes_32())
                .encode()
                .as_str()
                .to_owned()
        };
        let ip = IpAddr::V4(Ipv4Addr::new(
            198,
            51,
            u8::try_from(i / 250)?,
            u8::try_from((i % 250) + 1)?,
        ));
        hub.handle_client_message(
            &mut peer_slot,
            ClientMessage::Knock {
                capability_token: token,
                display_name: format!("FloodPeer-{i}"),
            },
            ip,
            Some("FloodAgent/1.0"),
            &sink,
            now,
        );

        let pending = hub.pending_knocks();
        assert!(
            pending.len() <= MAX_LOBBY_WAITERS,
            "{}",
            repro(
                seed,
                test_name,
                &format!(
                    "lobby exceeded MAX_LOBBY_WAITERS ({}/{MAX_LOBBY_WAITERS}) at i={i}",
                    pending.len()
                )
            )
        );

        if let Some((code, _)) = *close_rx.borrow_and_update() {
            if code == WS_CLOSE_CAPACITY {
                capacity_closes += 1;
            } else if code == WS_CLOSE_UNAUTHORIZED {
                unauth_closes += 1;
            }
        } else if let Ok(msg) = data_rx.try_recv() {
            assert!(
                matches!(msg, ServerMessage::LobbyWaiting { .. }),
                "{}",
                repro(
                    seed,
                    test_name,
                    "non-LobbyWaiting message sent to knocking peer"
                )
            );
            held_receivers.push((data_rx, close_rx));
        }
    }

    assert_eq!(
        hub.pending_knocks().len(),
        MAX_LOBBY_WAITERS,
        "{}",
        repro(
            seed,
            test_name,
            "expected lobby filled exactly to MAX_LOBBY_WAITERS"
        )
    );
    assert_eq!(
        unauth_closes,
        100,
        "{}",
        repro(
            seed,
            test_name,
            "expected all 100 invalid-token knocks closed 4001"
        )
    );
    assert_eq!(
        capacity_closes,
        100 - MAX_LOBBY_WAITERS,
        "{}",
        repro(seed, test_name, "expected 84 overflow knocks closed 4009")
    );
    assert_eq!(
        hub.total_staged_approvals(),
        MAX_LOBBY_WAITERS,
        "{}",
        repro(
            seed,
            test_name,
            "staged approvals must be strictly bounded by MAX_LOBBY_WAITERS"
        )
    );

    // 2B. Verify live TCP socket cap (32 concurrent sockets; 33rd gets 429).
    let mut open_ws = Vec::new();
    for i in 0..MAX_CONCURRENT_SOCKETS {
        let mut req = format!("ws://{addr}/ws").into_client_request()?;
        req.headers_mut()
            .insert("Origin", HeaderValue::from_str(origin)?);
        req.headers_mut().insert(
            "X-Forwarded-For",
            HeaderValue::from_str(&format!("203.0.113.{}", 50 + i))?,
        );
        let (ws, _) = tokio_tungstenite::connect_async(req).await?;
        open_ws.push(ws);
    }
    assert_eq!(
        server.active_sockets(),
        MAX_CONCURRENT_SOCKETS,
        "{}",
        repro(seed, test_name, "active_sockets mismatch at socket cap")
    );

    let overflow_http = send_raw_http(
        addr,
        &format!(
            "GET /healthz HTTP/1.1\r\nHost: {addr}\r\nX-Forwarded-For: 203.0.113.250\r\nConnection: close\r\n\r\n"
        ),
    )
    .await?;
    assert_eq!(
        overflow_http.status,
        429,
        "{}",
        repro(
            seed,
            test_name,
            "33rd concurrent socket must fail closed with 429"
        )
    );

    // 2C. Server tears down cleanly within < 250ms even under full socket saturation.
    let stop_start = Instant::now();
    server.stop().await?;
    assert!(
        stop_start.elapsed() < Duration::from_millis(250),
        "{}",
        repro(seed, test_name, "saturated server teardown exceeded 250ms")
    );
    drop(open_ws);
    drop(held_receivers);
    Ok(())
}

// ============================================================================
// Class 5: Host / Origin / Open-Redirect / CSWSH Header Injection
// ============================================================================

#[tokio::test]
async fn fuzz_class5_host_origin_open_redirect_cswsh_rejected_fail_closed() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_class5_host_origin_open_redirect_cswsh_rejected_fail_closed";

    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let mut params = StartRoomParams::loopback(3, IngressMode::Serve, origin);
    params.rate_limit = RateLimitConfig {
        requests_per_window: 1_000,
        window: Duration::from_secs(60),
        burst: 1_000,
        max_tracked_ips: 4096,
    };
    let addr = server.start(params).await?;
    let active_id = server
        .session()
        .ok_or("missing active session")?
        .room_id()
        .encode();

    // 5A. CSWSH: hostile / missing / duplicate / prefix-lookalike Origin headers rejected on /ws.
    let hostile_origins = [
        None,
        Some(""),
        Some("http://room.tail1234.ts.net"),
        Some("https://evil.example"),
        Some("https://room.tail1234.ts.net.evil.example"),
        Some("https://evil.example?https://room.tail1234.ts.net"),
        Some("https://room.tail1234.ts.net/path"),
        Some("null"),
    ];
    for bad_origin in hostile_origins {
        let mut req = format!("ws://{addr}/ws").into_client_request()?;
        if let Some(o) = bad_origin {
            req.headers_mut()
                .insert("Origin", HeaderValue::from_str(o)?);
        }
        assert!(
            tokio_tungstenite::connect_async(req).await.is_err(),
            "{}",
            repro(
                seed,
                test_name,
                &format!("CSWSH Origin {bad_origin:?} was not rejected")
            )
        );
    }

    // Duplicate Origin headers (even if one matches) must fail closed with 403.
    let dup_origin_req = format!(
        "GET /ws HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: {origin}\r\nOrigin: https://evil.example\r\n\r\n"
    );
    let dup_resp = send_raw_http(addr, &dup_origin_req).await?;
    assert_eq!(
        dup_resp.status,
        403,
        "{}",
        repro(seed, test_name, "duplicate Origin header must return 403")
    );

    // 5B. Host / X-Forwarded-Host injection & open-redirect paths: zero 3xx, zero Location, zero reflection.
    let hostile_requests = [
        format!(
            "GET /r/{active_id} HTTP/1.1\r\nHost: evil.example\r\nX-Forwarded-Host: evil.example\r\nConnection: close\r\n\r\n"
        ),
        "GET //evil.example/ HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n"
            .to_owned(),
        "GET /r//evil.example HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n"
            .to_owned(),
        "GET /assets/../Cargo.toml HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n"
            .to_owned(),
        "GET /assets/%2e%2e/Cargo.toml HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n"
            .to_owned(),
        "GET /healthz HTTP/1.1\r\nHost: evil.example:443\r\nX-Forwarded-Host: attacker.invalid\r\nConnection: close\r\n\r\n"
            .to_owned(),
    ];
    for (idx, raw_req) in hostile_requests.iter().enumerate() {
        let resp = send_raw_http(addr, raw_req).await?;
        assert!(
            !(300..400).contains(&resp.status),
            "{}",
            repro(
                seed,
                test_name,
                &format!(
                    "hostile request #{idx} caused 3xx redirect ({})",
                    resp.status
                )
            )
        );
        assert!(
            !resp.headers.contains_key("location"),
            "{}",
            repro(
                seed,
                test_name,
                &format!("hostile request #{idx} emitted Location header")
            )
        );
        assert!(
            !resp.raw_head.contains("evil.example")
                && !resp.body.contains("evil.example")
                && !resp.raw_head.contains("attacker.invalid")
                && !resp.body.contains("attacker.invalid"),
            "{}",
            repro(
                seed,
                test_name,
                &format!("hostile request #{idx} reflected attacker Host header")
            )
        );
    }

    // 5C. Seeded fuzzing of validate_https_origin and validate_custom_url against open-redirect/injection payloads.
    let poison_urls = [
        "http://evil.example",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "https://room.tail1234.ts.net@evil.example",
        "https://evil.example\\@room.tail1234.ts.net",
        "https://evil.example/a/../b",
        "https://evil.example/%2e%2e/secret",
        "https://evil.example/%252e%252e/secret",
        "https://evil.example?next=https://attacker.example",
        "https://evil.example#frag",
        "https://evil.example\r\nLocation: https://attacker.example",
    ];
    for u in poison_urls {
        assert!(
            validate_https_origin(u).is_err(),
            "{}",
            repro(
                seed,
                test_name,
                &format!("validate_https_origin accepted hostile URL {u:?}")
            )
        );
        assert!(
            validate_custom_url(u).is_err(),
            "{}",
            repro(
                seed,
                test_name,
                &format!("validate_custom_url accepted hostile URL {u:?}")
            )
        );
    }

    // Random mutated URL corpus: must never panic.
    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789:/?#[]@!$&'()*+,;=%.-_\\ \r\n\0";
    for _ in 0..1_000usize {
        let len = rng.range(128);
        let mut s = String::with_capacity(len + 8);
        s.push_str("https://");
        for _ in 0..len {
            s.push(char::from(alphabet[rng.range(alphabet.len())]));
        }
        let _ = validate_https_origin(&s);
        let _ = validate_custom_url(&s);
    }

    server.stop().await?;
    Ok(())
}

// ============================================================================
// Pillar 5 Approval Replay / Tampering & #fragment Leak Checks
// ============================================================================

#[test]
fn fuzz_pillar5_approval_replay_tampering_and_fragment_leak_checks() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_pillar5_approval_replay_tampering_and_fragment_leak_checks";

    let tmp = FuzzTempDir::new("p5")?;
    let mut store = AdmitApprovalStore::with_fallback_dir(tmp.path());
    let now = Instant::now();

    // 1. Stage request -> anti-self-approval -> human confirm -> 0600 disk check (zero token on disk) ->
    //    tampered payload rejected -> wrong token rejected -> valid consume -> replay rejected.
    let room_id = RoomId::from_bytes(rng.next_bytes_16());
    let peer_id = PeerId::from_bytes(rng.next_bytes_16());
    let name = DisplayName::parse("Alice")?;
    let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42));
    let payload_val = json!({
        "room_id": room_id.encode(),
        "peer_id": peer_id.encode(),
        "display_name": name.as_str(),
        "client_ip": ip.to_string(),
    });
    let canonical = canonicalize_json(&payload_val)?;

    let card = store.stage_request(
        ACTION_ADMIT_PEER,
        &canonical,
        "agent:attacker",
        ApprovalCardMetadata {
            client_ip: Some(ip),
            user_agent: "FuzzBrowser/1.0".to_owned(),
            peer_id: Some(peer_id),
            display_name: Some(name.as_str().to_owned()),
        },
        now,
    )?;

    // Anti-self-approval: same actor or non-human rejected.
    assert!(
        matches!(
            store.confirm_approval(card.approval_id, "agent:attacker", true, now),
            Err(ApprovalError::SelfApprovalRejected)
        ),
        "{}",
        repro(seed, test_name, "self-approval was not rejected")
    );
    assert!(
        matches!(
            store.confirm_approval(card.approval_id, "agent:other", false, now),
            Err(ApprovalError::SelfApprovalRejected)
        ),
        "{}",
        repro(seed, test_name, "non-human confirmation was not rejected")
    );

    // Human confirms -> mints single-use 256-bit ApprovalToken strictly in memory.
    let (_, approval_token) = store.confirm_approval(card.approval_id, "human:host", true, now)?;
    let raw_token_hex = approval_token.encode();

    // Verify persisted 0600 apr_<hex>.json file NEVER contains the 256-bit ApprovalToken.
    let disk_path = tmp
        .path()
        .join(format!("{}.json", card.approval_id.encode()));
    let mode = fs::symlink_metadata(&disk_path)?.permissions().mode() & 0o777;
    assert_eq!(
        mode,
        0o600,
        "{}",
        repro(seed, test_name, "approval card file mode must be 0600")
    );
    let disk_contents = fs::read_to_string(&disk_path)?;
    assert!(
        !disk_contents.contains(raw_token_hex.as_str()),
        "{}",
        repro(
            seed,
            test_name,
            "256-bit ApprovalToken leaked into apr_<hex>.json on disk"
        )
    );

    // Wrong token rejected.
    let wrong_token = ApprovalToken::generate()?;
    assert!(
        matches!(
            store.consume_token(
                card.approval_id,
                &wrong_token,
                ACTION_ADMIT_PEER,
                &canonical,
                now
            ),
            Err(ApprovalError::TokenMismatch)
        ),
        "{}",
        repro(seed, test_name, "wrong ApprovalToken was accepted")
    );

    // Tampered payload (mutated peer_id or action) rejected via BLAKE3 mismatch.
    let tampered_val = json!({
        "room_id": room_id.encode(),
        "peer_id": PeerId::from_bytes(rng.next_bytes_16()).encode(),
        "display_name": name.as_str(),
        "client_ip": ip.to_string(),
    });
    let tampered_bytes = canonicalize_json(&tampered_val)?;
    assert!(
        matches!(
            store.consume_token(
                card.approval_id,
                &approval_token,
                ACTION_ADMIT_PEER,
                &tampered_bytes,
                now
            ),
            Err(ApprovalError::PayloadMismatch)
        ),
        "{}",
        repro(seed, test_name, "tampered payload passed BLAKE3 check")
    );
    assert!(
        matches!(
            store.consume_token(
                card.approval_id,
                &approval_token,
                "owo_room_share_terminal",
                &canonical,
                now
            ),
            Err(ApprovalError::PayloadMismatch)
        ),
        "{}",
        repro(seed, test_name, "tampered action passed BLAKE3 check")
    );

    // Valid single-use consumption succeeds once; immediate replay fails closed.
    let _ = store.consume_token(
        card.approval_id,
        &approval_token,
        ACTION_ADMIT_PEER,
        &canonical,
        now,
    )?;
    assert!(
        matches!(
            store.consume_token(
                card.approval_id,
                &approval_token,
                ACTION_ADMIT_PEER,
                &canonical,
                now
            ),
            Err(ApprovalError::TokenAlreadyUsed)
        ),
        "{}",
        repro(seed, test_name, "replayed ApprovalToken was accepted")
    );

    // Expired card (>= 120s) fails closed on approve.
    let exp_payload = AdmitPeerPayload::new(room_id, peer_id, &name, ip);
    let exp_bytes = exp_payload.to_canonical_bytes()?;
    let exp_card = store.stage_admit_peer(room_id, peer_id, &name, ip, Some("UA"), now)?;
    assert!(
        matches!(
            store.approve(
                exp_card.approval_id,
                ACTION_ADMIT_PEER,
                &exp_bytes,
                now + DEFAULT_APPROVAL_TTL,
            ),
            Err(ApprovalError::Expired)
        ),
        "{}",
        repro(seed, test_name, "expired approval card was not rejected")
    );

    // 2. `#fragment` leak checks: secret strictly after `#`, never in path/query/Debug/Display,
    //    and seeded hostile corpus never panics.
    for i in 0..200usize {
        let rid = RoomId::from_bytes(rng.next_bytes_16());
        let cap = CapabilityToken::from_bytes(rng.next_bytes_32());
        let cap_str = cap.encode();
        let payload = InvitePayload::new("https://room.tail1234.ts.net", cap.clone())?;
        let invite = encode_invite_url(&rid, &payload)?;
        let url_str = invite.expose_secret();

        let (before_hash, after_hash) = url_str
            .split_once('#')
            .ok_or("invite URL missing #fragment")?;
        assert!(
            !before_hash.contains('?') && !before_hash.contains(cap_str.as_str()),
            "{}",
            repro(
                seed,
                test_name,
                &format!("secret leaked before #fragment at i={i}")
            )
        );
        assert_eq!(
            format!("{invite:?}"),
            REDACTED,
            "{}",
            repro(seed, test_name, "InviteUrl Debug not redacted")
        );
        assert_eq!(
            format!("{invite}"),
            REDACTED,
            "{}",
            repro(seed, test_name, "InviteUrl Display not redacted")
        );
        assert!(
            !format!("{payload:?}").contains(cap_str.as_str()),
            "{}",
            repro(seed, test_name, "InvitePayload Debug leaked token")
        );

        // Query-string secret smuggling must fail closed.
        let smuggled = format!(
            "{INVITE_URL_PREFIX}{}?k={}#{after_hash}",
            rid.encode(),
            cap_str.as_str()
        );
        assert!(
            decode_invite_url(&smuggled).is_err(),
            "{}",
            repro(
                seed,
                test_name,
                "query-string smuggled invite URL was accepted"
            )
        );

        let (parsed_id, parsed_payload) = decode_invite_url(url_str)?;
        assert_eq!(
            parsed_id,
            rid,
            "{}",
            repro(seed, test_name, "decoded invite RoomId mismatch")
        );
        assert!(
            parsed_payload.token().verify(&cap),
            "{}",
            repro(seed, test_name, "decoded invite CapabilityToken mismatch")
        );
    }

    // Seeded hostile fragment fuzz corpus (2,000 inputs): zero panics.
    let alphabet =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_+/={}\":.,\\?# \t\r\n\0";
    for _ in 0..2_000usize {
        let len = rng.range(192);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            s.push(char::from(alphabet[rng.range(alphabet.len())]));
        }
        let _ = InvitePayload::decode_fragment(&s);
        let _ = decode_invite_url(&format!("{INVITE_URL_PREFIX}{s}#{s}"));
    }

    Ok(())
}

// ============================================================================
// Class 3: Phase 3 Raw WSS `watch`-Mode Stdin Injection & `upgrade_to_drive`
//          Spoofing (`0` bytes reach PTY master fd, WS close `1008` after 3)
// ============================================================================

struct FuzzPtyPair {
    master: OwnedFd,
    _slave: OwnedFd,
}

impl FuzzPtyPair {
    fn open(cols: u16, rows: u16) -> Result<Self, std::io::Error> {
        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let mut ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `openpty` initializes `master_fd` and `slave_fd` on return code 0 using `ws`.
        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `master_fd` and `slave_fd` are newly allocated valid FDs from `openpty`.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
        Ok(Self {
            master,
            _slave: slave,
        })
    }

    fn get_winsize(&self) -> Result<(u16, u16), std::io::Error> {
        // SAFETY: `libc::winsize` is a plain scalar struct; all-zero bytes is valid.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `master` is a valid PTY FD and `ws` is a valid mutable `libc::winsize`.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((ws.ws_col, ws.ws_row))
    }
}

async fn spawn_fuzz_mux_server(
    sock_path: &Path,
    pty: Arc<FuzzPtyPair>,
    received_stdin_bytes: Arc<AtomicUsize>,
) -> Result<tokio::task::JoinHandle<()>, Box<dyn std::error::Error + Send + Sync>> {
    let listener = UnixListener::bind(sock_path)?;
    fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))?;
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let pty_ref = Arc::clone(&pty);
            let stdin_counter = Arc::clone(&received_stdin_bytes);
            tokio::spawn(async move {
                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half);
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let (cols, rows) = pty_ref.get_winsize().unwrap_or((120, 36));
                let init_resize =
                    format!("{{\"type\":\"resize\",\"cols\":{cols},\"rows\":{rows}}}\n");
                if write_half.write_all(init_resize.as_bytes()).await.is_err() {
                    return;
                }
                let _ = write_half.flush().await;

                let mut line_buf = String::new();
                loop {
                    line_buf.clear();
                    match reader.read_line(&mut line_buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let Ok(val) = serde_json::from_str::<Value>(line_buf.trim()) else {
                                continue;
                            };
                            if val.get("type").and_then(Value::as_str) == Some("stdin")
                                && let Some(b64) = val.get("data").and_then(Value::as_str)
                                && let Ok(bytes) = BASE64_STANDARD.decode(b64.as_bytes())
                            {
                                stdin_counter.fetch_add(bytes.len(), Ordering::SeqCst);
                            }
                        }
                    }
                }
            });
        }
    });
    Ok(task)
}

async fn spawn_fuzz_pty_bridge(
    state: PtyBridgeState,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), Box<dyn std::error::Error + Send + Sync>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = build_pty_router(state);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((addr, task))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fuzz_class3_watch_mode_stdin_injection_and_upgrade_spoof() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_class3_watch_mode_stdin_injection_and_upgrade_spoof";

    let tmp = FuzzTempDir::new("c3")?;
    let mux_sock = tmp.path().join("mux.sock");
    let pty = Arc::new(FuzzPtyPair::open(120, 36)?);
    let received_stdin_bytes = Arc::new(AtomicUsize::new(0));
    let mux_task = spawn_fuzz_mux_server(
        &mux_sock,
        Arc::clone(&pty),
        Arc::clone(&received_stdin_bytes),
    )
    .await?;

    let grants = Arc::new(PtyGrantStore::new());
    let kill_switch = Arc::new(KillSwitch::new());
    let state = PtyBridgeState::new(
        Arc::clone(&grants),
        Arc::clone(&kill_switch),
        None,
        mux_sock,
    )
    .with_mux_peer_policy(PeerAuthPolicy::default());
    let (addr, server_task) = spawn_fuzz_pty_bridge(state).await?;

    let session_id = NonZeroU64::new(42).ok_or("non-zero session id")?;

    for round in 0..6usize {
        let peer_id = format!("watch-attacker-{round}");
        let approval_id = ApprovalId::generate()?;
        let _grant = grants.issue_grant(
            PtyGrantRequest {
                peer_id: peer_id.clone(),
                mux_session_id: session_id,
                mode: PtyMode::Watch,
                approval_id,
                ttl: Duration::from_secs(60),
                peer_label: None,
            },
            Instant::now(),
        )?;

        let mut req = format!("ws://{addr}/ws/pty/{}", session_id.get()).into_client_request()?;
        req.headers_mut()
            .insert(PEER_ID_HEADER, HeaderValue::from_str(&peer_id)?);
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;

        // Drain initial authoritative resize frame.
        let init = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await?
            .ok_or("missing initial resize frame")??;
        let init_text = init.into_text()?;
        assert!(
            init_text.contains("\"type\":\"resize\""),
            "{}",
            repro(
                seed,
                test_name,
                &format!("expected initial resize frame, got {init_text}")
            )
        );

        // Spoof upgrade_to_drive and peer resize before injecting 3 raw stdin payloads.
        ws.send(ClientMsg::Text(r#"{"type":"upgrade_to_drive"}"#.into()))
            .await?;
        ws.send(ClientMsg::Text(
            r#"{"type":"resize","cols":10,"rows":5}"#.into(),
        ))
        .await?;

        for attempt in 0..3usize {
            let payload_len = 8 + rng.range(48);
            let mut raw_bytes = vec![0u8; payload_len];
            for b in &mut raw_bytes {
                *b = (rng.next_u64() & 0xff) as u8;
            }
            if (round + attempt).is_multiple_of(2) {
                let b64 = BASE64_STANDARD.encode(&raw_bytes);
                ws.send(ClientMsg::Text(
                    json!({ "type": "stdin", "data": b64 }).to_string().into(),
                ))
                .await?;
            } else {
                ws.send(ClientMsg::Binary(raw_bytes.into())).await?;
            }
        }

        // Wait for server-initiated WebSocket Close 1008 (Policy Violation).
        let mut saw_1008 = false;
        for _ in 0..16usize {
            match tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
                Ok(Some(Ok(ClientMsg::Close(Some(frame))))) => {
                    assert_eq!(
                        u16::from(frame.code),
                        WS_CLOSE_POLICY_VIOLATION,
                        "{}",
                        repro(
                            seed,
                            test_name,
                            &format!("round {round}: expected close 1008, got {:?}", frame.code)
                        )
                    );
                    saw_1008 = true;
                    break;
                }
                Ok(Some(Ok(_))) => continue,
                _ => break,
            }
        }
        assert!(
            saw_1008,
            "{}",
            repro(
                seed,
                test_name,
                &format!(
                    "round {round}: server did not close with 1008 after 3 watch-mode stdin violations"
                )
            )
        );
    }

    assert_eq!(
        received_stdin_bytes.load(Ordering::SeqCst),
        0,
        "{}",
        repro(
            seed,
            test_name,
            "watch-mode stdin injection leaked bytes to PTY master / mux socket"
        )
    );
    assert_eq!(
        pty.get_winsize()?,
        (120, 36),
        "{}",
        repro(
            seed,
            test_name,
            "peer resize spoof mutated host PTY geometry"
        )
    );

    server_task.abort();
    mux_task.abort();
    Ok(())
}

// ============================================================================
// Class 4: Phase 3 Unauthorized `session_id` Probing Matrix (Uniform 403)
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fuzz_class4_unauthorized_session_id_probing_matrix() -> TestResult {
    let mut rng = FuzzRng::from_env()?;
    let seed = rng.seed();
    let test_name = "fuzz_class4_unauthorized_session_id_probing_matrix";

    let tmp = FuzzTempDir::new("c4")?;
    let mux_sock = tmp.path().join("mux.sock");
    let grants = Arc::new(PtyGrantStore::new());
    let kill_switch = Arc::new(KillSwitch::new());

    // Grant session 42 ONLY to `peer-authorized`; session 99 is ungranted; others nonexistent.
    let granted_session = NonZeroU64::new(42).ok_or("non-zero session id")?;
    let _grant = grants.issue_grant(
        PtyGrantRequest {
            peer_id: "peer-authorized".to_owned(),
            mux_session_id: granted_session,
            mode: PtyMode::Watch,
            approval_id: ApprovalId::generate()?,
            ttl: Duration::from_secs(60),
            peer_label: None,
        },
        Instant::now(),
    )?;

    let state = PtyBridgeState::new(
        Arc::clone(&grants),
        Arc::clone(&kill_switch),
        None,
        mux_sock,
    )
    .with_mux_peer_policy(PeerAuthPolicy::default());
    let (addr, server_task) = spawn_fuzz_pty_bridge(state).await?;

    let mut probes: Vec<String> = vec![
        "42".to_owned(),
        "99".to_owned(),
        "0".to_owned(),
        "1".to_owned(),
        u64::MAX.to_string(),
        "18446744073709551616".to_owned(),
        "-1".to_owned(),
        "-999999".to_owned(),
        "abc".to_owned(),
        "42abc".to_owned(),
        "0x2a".to_owned(),
        "null".to_owned(),
        "%2e%2e".to_owned(),
    ];
    for _ in 0..32usize {
        let random_id = (rng.next_u64() | 1).to_string();
        probes.push(random_id);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ProbeSignature {
        status: u16,
        body: String,
        content_type: Option<String>,
        cache_control: Option<String>,
        content_length: Option<String>,
    }

    let mut baseline: Option<ProbeSignature> = None;

    for probe_id in &probes {
        for peer_header in [Some("peer-attacker"), Some("peer-other"), None] {
            let auth_line = match peer_header {
                Some(peer) => format!("{PEER_ID_HEADER}: {peer}\r\n"),
                None => String::new(),
            };
            let req = format!(
                "GET /ws/pty/{probe_id} HTTP/1.1\r\nHost: {addr}\r\n{auth_line}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            );
            let resp = send_raw_http(addr, &req).await?;
            assert_eq!(
                resp.status,
                403,
                "{}",
                repro(
                    seed,
                    test_name,
                    &format!(
                        "probe {probe_id:?} (peer={peer_header:?}) returned status {}",
                        resp.status
                    )
                )
            );
            assert_eq!(
                resp.body,
                UNIFORM_FORBIDDEN_BODY,
                "{}",
                repro(
                    seed,
                    test_name,
                    &format!(
                        "probe {probe_id:?} returned non-uniform body {:?}",
                        resp.body
                    )
                )
            );

            let sig = ProbeSignature {
                status: resp.status,
                body: resp.body.clone(),
                content_type: resp.headers.get("content-type").cloned(),
                cache_control: resp.headers.get("cache-control").cloned(),
                content_length: resp.headers.get("content-length").cloned(),
            };
            if let Some(ref expected) = baseline {
                assert_eq!(
                    &sig,
                    expected,
                    "{}",
                    repro(
                        seed,
                        test_name,
                        &format!(
                            "existence oracle detected for probe {probe_id:?}: {sig:?} != {expected:?}"
                        )
                    )
                );
            } else {
                baseline = Some(sig);
            }
        }
    }

    server_task.abort();
    Ok(())
}
