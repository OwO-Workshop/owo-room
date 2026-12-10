//! Integration tests for `owo_ctl::logging` adoption (`[LOG-03]`):
//! - `~/Library/Logs/OwO/room.jsonl` emission with `0700` dir / `0600` file permissions
//! - Live `[logging]` reload via `owod.sock` (`state.get` + `event.subscribe` + `logging.changed`)
//! - Standalone `kqueue` fallback reload via `owo.toml`
//! - `SignalingHub` structured JSONL lifecycle events with strict `ADR-0002` redaction
//!   (zero room tokens, cryptographic keys, BYO TURN credentials, `#<payload>` fragments, or SDP)

use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    BackoffConfig, CtlServerSession, CtlUnixListener, Envelope, HelloSnapshot, LogLevel,
    MAX_FRAME_BYTES, ServerConfig, StateEntry, StateGetResult, SummaryState, ThemePreset,
    read_frame, write_frame,
};
use owo_room_core::approval::AdmitApprovalStore;
use owo_room_core::peer::HostSeatToken;
use owo_room_core::token::{CapabilityToken, RoomId};
use owo_room_server::signaling::{ClientMessage, IceServer, PeerSink, SignalingHub};
use owo_roomd::ctl_client::{CtlClientConfig, CtlClientHandle};
use owo_roomd::daemon::SessionGuard;
use owo_roomd::logging::build_room_logger;
use serde_json::{Map, Value, json};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::var_os("OWO_TEST_TMPDIR")
            .or_else(|| std::env::var_os("TMPDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let base = root.join(format!("or-log-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&base)?;
        Ok(Self(base))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

#[test]
fn owod_logging_changed_reloads_level_live_with_zero_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("owod")?;
    let owod_sock = dir.path().join("owod.sock");
    let log_dir = dir.path().join("logs");

    let logger = Arc::new(build_room_logger(None, Some(log_dir.clone()), None)?);
    assert_eq!(logger.level(), LogLevel::Info);

    let sock_srv = owod_sock.clone();
    let server_stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&server_stop);
    let (push_tx, push_rx) = std::sync::mpsc::channel::<()>();

    let mock_owod = thread::spawn(move || -> Result<(), String> {
        let listener = CtlUnixListener::bind(&sock_srv).map_err(|e| e.to_string())?;
        let (stream, peer) = listener.accept_verified().map_err(|e| e.to_string())?;
        let mut session = CtlServerSession::new(stream, peer);
        let _ = session
            .accept_hello(
                &ServerConfig::default(),
                "ses_0000000000000041".to_owned(),
                HelloSnapshot {
                    theme_preset: ThemePreset::OwoBrass,
                    config_rev: 1,
                },
            )
            .map_err(|e| e.to_string())?;
        let mut raw = session.into_inner();

        // 1. register
        match read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())? {
            Envelope::Req { id, method, .. } if method == "register" => {
                write_frame(
                    &mut raw,
                    &Envelope::ResOk {
                        id,
                        result: Map::new(),
                    },
                    MAX_FRAME_BYTES,
                )
                .map_err(|e| e.to_string())?;
            }
            other => return Err(format!("expected register, got {other:?}")),
        }

        // 2. state.get (typed StateGetResult with canonical `payload` field -> warn)
        match read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())? {
            Envelope::Req { id, method, .. } if method == "state.get" => {
                let mut payload = Map::new();
                payload.insert("level".to_owned(), Value::String("warn".to_owned()));
                payload.insert("services".to_owned(), Value::Object(Map::new()));
                let state_res = StateGetResult {
                    entries: vec![StateEntry {
                        service_id: "control".to_owned(),
                        key: "logging".to_owned(),
                        summary_state: Some(SummaryState::Idle),
                        updated_at_unix_ms: 1_700_000_000_000,
                        payload,
                    }],
                };
                let Value::Object(res) =
                    serde_json::to_value(&state_res).map_err(|e| e.to_string())?
                else {
                    return Err("expected StateGetResult object".to_owned());
                };
                write_frame(
                    &mut raw,
                    &Envelope::ResOk { id, result: res },
                    MAX_FRAME_BYTES,
                )
                .map_err(|e| e.to_string())?;
            }
            other => return Err(format!("expected state.get, got {other:?}")),
        }

        // 3. event.subscribe (["logging.changed"])
        match read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())? {
            Envelope::Req { id, method, .. } if method == "event.subscribe" => {
                write_frame(
                    &mut raw,
                    &Envelope::ResOk {
                        id,
                        result: Map::new(),
                    },
                    MAX_FRAME_BYTES,
                )
                .map_err(|e| e.to_string())?;
            }
            other => return Err(format!("expected event.subscribe, got {other:?}")),
        }

        // Wait until the test verifies state.get applied Warn, then push logging.changed -> Debug.
        let _ = push_rx.recv_timeout(Duration::from_secs(3));
        let mut params = Map::new();
        params.insert(
            "topic".to_owned(),
            Value::String("logging.changed".to_owned()),
        );
        params.insert(
            "source_service".to_owned(),
            Value::String("control".to_owned()),
        );
        params.insert(
            "payload".to_owned(),
            json!({
                "level": "warn",
                "services": { "room": "debug" },
                "max_file_mb": 10,
                "max_rotated_files": 5
            }),
        );
        write_frame(
            &mut raw,
            &Envelope::Notify {
                method: "event.emit".to_owned(),
                seq: Some(1),
                ts_ms: Some(1_700_000_000_000),
                params,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        while !stop_srv.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    });

    assert!(wait_for_file(&owod_sock, Duration::from_secs(2)));

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut cfg = CtlClientConfig::new(owod_sock, None);
    cfg.backoff = BackoffConfig {
        initial_ms: 50,
        max_ms: 200,
        jitter_pct: 0,
    };
    cfg.subscribe_logging = true;
    cfg.logger = Some(Arc::clone(&logger));

    let handle = CtlClientHandle::spawn(cfg, SessionGuard::new(), Arc::clone(&shutdown))?;

    // First verify initial state.get ("control"/"logging" -> Warn) applied live.
    let warn_deadline = Instant::now() + Duration::from_secs(3);
    while logger.level() != LogLevel::Warn && Instant::now() < warn_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(logger.level(), LogLevel::Warn);

    // Trigger live logging.changed event and verify upgrade to Debug.
    let _ = push_tx.send(());
    let deadline = Instant::now() + Duration::from_secs(3);
    while logger.level() != LogLevel::Debug && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }

    server_stop.store(true, Ordering::Release);
    handle.stop();
    mock_owod.join().map_err(|_| "mock_owod panicked")??;
    assert_eq!(logger.level(), LogLevel::Debug);

    // Verify room.jsonl was created with 0700 dir / 0600 file and logged logging.reloaded.
    let log_path = log_dir.join("room.jsonl");
    assert!(log_path.exists());
    assert_eq!(fs::metadata(&log_dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&log_path)?.permissions().mode() & 0o777, 0o600);
    let content = fs::read_to_string(&log_path)?;
    assert!(content.contains("\"event\":\"logging.reloaded\""));
    assert!(content.contains("\"source\":\"owod_logging_changed\""));
    Ok(())
}

#[test]
fn signaling_lifecycle_emits_room_jsonl_with_zero_secret_leakage()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("sig")?;
    let log_dir = dir.path().join("logs");
    let logger = Arc::new(build_room_logger(None, Some(log_dir.clone()), None)?);
    logger.set_level(LogLevel::Trace);

    let room_id = RoomId::generate()?;
    let cap_token = CapabilityToken::generate()?;
    let host_token = HostSeatToken::generate()?;
    let turn_secret = "turn_super_secret_cred_999";
    let ice_servers = vec![IceServer {
        urls: vec!["turns:turn.example.com:5349".to_owned()],
        username: Some("turn_user_secret".to_owned()),
        credential: Some(serde_json::from_value(json!(turn_secret))?),
    }];

    let hub = SignalingHub::new(
        room_id,
        cap_token.clone(),
        host_token.clone(),
        5,
        ice_servers,
        AdmitApprovalStore::new(),
    )
    .with_logger(Arc::clone(&logger));

    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let now = Instant::now();

    // 1. Host joins.
    let (host_sink, _host_rx, _host_close) = PeerSink::channel();
    let mut host_peer = None;
    let host_tok_str = host_token.encode();
    assert!(!hub.handle_client_message(
        &mut host_peer,
        ClientMessage::HostJoin {
            host_seat_token: host_tok_str.as_str().to_owned(),
            display_name: "Host".to_owned(),
        },
        ip,
        None,
        &host_sink,
        now,
    ));

    // 2. Guest knocks with capability_token and is admitted.
    let (guest_sink, _guest_rx, _guest_close) = PeerSink::channel();
    let mut guest_peer = None;
    let cap_tok_str = cap_token.encode();
    assert!(!hub.handle_client_message(
        &mut guest_peer,
        ClientMessage::Knock {
            capability_token: cap_tok_str.as_str().to_owned(),
            display_name: "Guest".to_owned(),
        },
        ip,
        None,
        &guest_sink,
        now,
    ));
    let pending = hub.pending_knocks();
    assert_eq!(pending.len(), 1);
    let guest_id = hub.admit_peer(pending[0].approval_id, now)?;

    // 3. Host relays an SDP offer containing ice-pwd material (must never appear in logs).
    let sdp_secret = "v=0\r\na=ice-pwd:supersecreticepwd12345\r\n";
    assert!(!hub.handle_client_message(
        &mut host_peer,
        ClientMessage::SignalOffer {
            to: guest_id.to_string(),
            sdp: sdp_secret.to_owned(),
        },
        ip,
        None,
        &host_sink,
        now,
    ));

    // 4. Host kicks guest.
    hub.kick_peer(guest_id)?;

    let log_path = log_dir.join("room.jsonl");
    assert!(log_path.exists());
    assert_eq!(fs::metadata(&log_path)?.permissions().mode() & 0o777, 0o600);

    let raw = fs::read_to_string(&log_path)?;
    for expected_event in [
        "peer.host_joined",
        "peer.knock_received",
        "peer.admitted",
        "signaling.relay",
        "peer.kicked",
    ] {
        assert!(
            raw.contains(expected_event),
            "expected {expected_event} in room.jsonl"
        );
    }

    for (idx, forbidden) in [
        host_tok_str.as_str(),
        cap_tok_str.as_str(),
        turn_secret,
        "turn_user_secret",
        "supersecreticepwd12345",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            !raw.contains(forbidden),
            "ADR-0002 violation: room.jsonl leaked forbidden sentinel #{idx}"
        );
    }
    Ok(())
}
