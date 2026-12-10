//! Integration tests for `libexec/owo-roomd` daemon skeleton (`ROOM-03`).

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use owo_ctl::{
    BackoffConfig, ClientIdentity, CtlClient, CtlServerSession, CtlUnixListener, Envelope,
    ErrorCode, HelloParams, HelloSnapshot, MAX_FRAME_BYTES, MAX_JSON_DEPTH, MIN_PROTOCOL_VERSION,
    PROTOCOL_NAME, PROTOCOL_VERSION, PeerRole, ServerConfig, ThemePreset, read_frame, write_frame,
};
use owo_room_core::config::{RoomConfig, write_atomic_0600};
use owo_roomd::ctl_client::{BUSY_REASON_ACTIVE_CALL, CtlClientConfig, CtlClientHandle};
use owo_roomd::daemon::SessionGuard;
use owo_roomd::service::{RoomServiceConfig, run_daemon};
use serde_json::{Map, Value, json};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("or-{tag}-{}-{seq}", std::process::id()));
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
        thread::sleep(Duration::from_millis(15));
    }
    false
}

fn test_hello_snapshot() -> HelloSnapshot {
    HelloSnapshot {
        theme_preset: ThemePreset::OwoBrass,
        config_rev: 0,
    }
}

fn test_hello_params() -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        role: PeerRole::Client,
        client: ClientIdentity {
            service_id: None,
            version: "0.1.0".to_owned(),
            pid: std::process::id(),
            instance_id: "integration-test".to_owned(),
        },
        capabilities: vec!["command.invoke".to_owned()],
    }
}

#[test]
fn binary_socket_0600_flock_contention_and_sigterm_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("bin")?;
    let sock = dir.path().join("c.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    let bin = env!("CARGO_BIN_EXE_owo-roomd");
    let mut first = Command::new(bin)
        .arg("--socket")
        .arg(&sock)
        .arg("--config")
        .arg(&cfg_path)
        .env("OWO_CTL_SOCK", dir.path().join("missing-owod.sock"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    assert!(
        wait_for_file(&sock, Duration::from_secs(3)),
        "first owo-roomd did not create control.sock in time"
    );

    // Verify 0600 permissions on control.sock.
    let mode = fs::symlink_metadata(&sock)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "control.sock must be 0600");

    // Second instance against the same lockfile must fail fast with a clear error.
    let second = Command::new(bin)
        .arg("--socket")
        .arg(&sock)
        .arg("--config")
        .arg(&cfg_path)
        .env("OWO_CTL_SOCK", dir.path().join("missing-owod.sock"))
        .output()?;
    assert!(
        !second.status.success(),
        "second owo-roomd must fail when flock is held"
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("lock") || stderr.contains("in use"),
        "expected lock contention error, got: {stderr}"
    );

    // Send SIGTERM and verify clean exit + socket unlink.
    let pid = i32::try_from(first.id())?;
    // SAFETY: `pid` is our own freshly spawned child process.
    let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(rc, 0, "SIGTERM send failed");

    let status = first.wait()?;
    assert!(
        status.success(),
        "owo-roomd should exit 0 on SIGTERM, got: {status}"
    );
    assert!(
        !sock.exists(),
        "owned control.sock should be unlinked on SIGTERM shutdown"
    );

    Ok(())
}

#[test]
fn control_socket_peertoken_handshake_and_oversized_deep_frame_rejection()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("ctl")?;
    let sock = dir.path().join("c.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_daemon = Arc::clone(&shutdown);
    let guard = SessionGuard::new();
    let svc_cfg = RoomServiceConfig::new(sock.clone(), cfg_path);

    let daemon_thread = thread::spawn(move || run_daemon(svc_cfg, shutdown_daemon, guard));
    assert!(wait_for_file(&sock, Duration::from_secs(3)));

    // 1. Valid same-UID peer completes LOCAL_PEERTOKEN + hello handshake and invokes room.version.
    let mut client = CtlClient::connect(&sock, Duration::from_secs(2))?;
    let hello_res = client.handshake(&test_hello_params())?;
    assert_eq!(hello_res.protocol, PROTOCOL_NAME);

    let health = client.call("health.get", Map::new())?;
    assert_eq!(health.get("zero_idle_ports"), Some(&Value::Bool(true)));

    let mut invoke_params = Map::new();
    invoke_params.insert(
        "command".to_owned(),
        Value::String("room.version".to_owned()),
    );
    invoke_params.insert("arguments".to_owned(), Value::Object(Map::new()));
    let ver = client.call("command.invoke", invoke_params)?;
    assert_eq!(
        ver.get("service_id"),
        Some(&Value::String("room".to_owned()))
    );
    drop(client);

    // 2. Oversized frame (> 256 KiB) returns structured FrameTooLarge error without crashing daemon.
    {
        let mut raw = UnixStream::connect(&sock)?;
        raw.set_read_timeout(Some(Duration::from_secs(2)))?;
        raw.set_write_timeout(Some(Duration::from_secs(2)))?;
        let oversized_len = u32::try_from(MAX_FRAME_BYTES + 1)?;
        raw.write_all(&oversized_len.to_be_bytes())?;
        let reply = read_frame(&mut raw, MAX_FRAME_BYTES)?;
        match reply {
            Envelope::ResErr { error, .. } => {
                assert_eq!(error.code, ErrorCode::FrameTooLarge);
            }
            other => return Err(format!("expected ResErr FrameTooLarge, got {other:?}").into()),
        }
    }

    // 3. Deep JSON frame (depth 65 > 64) returns structured InvalidFrame/depth error without crashing.
    {
        let mut raw = UnixStream::connect(&sock)?;
        raw.set_read_timeout(Some(Duration::from_secs(2)))?;
        raw.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut deep = Vec::with_capacity((MAX_JSON_DEPTH + 1) * 2);
        deep.resize(MAX_JSON_DEPTH + 1, b'[');
        deep.resize((MAX_JSON_DEPTH + 1) * 2, b']');
        let deep_len = u32::try_from(deep.len())?;
        raw.write_all(&deep_len.to_be_bytes())?;
        raw.write_all(&deep)?;
        let reply = read_frame(&mut raw, MAX_FRAME_BYTES)?;
        match reply {
            Envelope::ResErr { error, .. } => {
                assert_eq!(error.code, ErrorCode::JsonDepthExceeded);
            }
            other => return Err(format!("expected ResErr depth exceeded, got {other:?}").into()),
        }
    }

    // 4. Daemon is still healthy after rejecting malformed peers, AND an idle connected peer
    // must not stall daemon shutdown (regression for 30 s read_frame block).
    let mut idle_client = CtlClient::connect(&sock, Duration::from_secs(2))?;
    let _ = idle_client.handshake(&test_hello_params())?;
    let _ = idle_client.call("ping", Map::new())?;

    let stop_start = Instant::now();
    shutdown.store(true, Ordering::Release);
    daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked")??;
    assert!(
        stop_start.elapsed() < Duration::from_secs(2),
        "idle control.sock peer must not stall shutdown"
    );
    drop(idle_client);
    Ok(())
}

#[test]
fn ctl_client_reconnects_via_dir_watcher_on_owod_sock_recreate()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("rec")?;
    let owod_sock = dir.path().join("owod.sock");

    let (reg_tx, reg_rx) = mpsc::channel::<String>();
    let server_stop = Arc::new(AtomicBool::new(false));

    // Spawn mock owod #1 that accepts one connection, completes hello + register, then drops socket.
    let sock1 = owod_sock.clone();
    let tx1 = reg_tx.clone();
    let mock1 = thread::spawn(move || -> Result<(), String> {
        let listener = CtlUnixListener::bind(&sock1).map_err(|e| e.to_string())?;
        let (stream, peer) = listener.accept_verified().map_err(|e| e.to_string())?;
        let mut session = CtlServerSession::new(stream, peer);
        let _ = session
            .accept_hello(
                &ServerConfig::default(),
                "ses_0000000000000001".to_owned(),
                test_hello_snapshot(),
            )
            .map_err(|e| e.to_string())?;
        let mut raw = session.into_inner();
        let frame = read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        if let Envelope::Req { id, method, params } = frame
            && method == "register"
        {
            let svc = params
                .get("service_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let _ = tx1.send(svc);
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
        // Drop stream and listener (unlinks owod.sock).
        Ok(())
    });

    assert!(wait_for_file(&owod_sock, Duration::from_secs(2)));

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut client_cfg = CtlClientConfig::new(owod_sock.clone(), None);
    // Use a long backoff so fast reconnect proves DirWatcher (EVFILT_VNODE) woke the client.
    client_cfg.backoff = BackoffConfig {
        initial_ms: 5_000,
        max_ms: 10_000,
        jitter_pct: 0,
    };
    let handle = CtlClientHandle::spawn(client_cfg, SessionGuard::new(), Arc::clone(&shutdown))?;

    // First registration succeeds.
    assert_eq!(reg_rx.recv_timeout(Duration::from_secs(3))?, "room");
    mock1.join().map_err(|_| "mock1 panicked")??;

    // Wait briefly for owod.sock to be unlinked, then recreate it with mock owod #2.
    thread::sleep(Duration::from_millis(80));
    let sock2 = owod_sock.clone();
    let tx2 = reg_tx;
    let stop2 = Arc::clone(&server_stop);
    let mock2 = thread::spawn(move || -> Result<(), String> {
        let listener = CtlUnixListener::bind(&sock2).map_err(|e| e.to_string())?;
        let (stream, peer) = listener.accept_verified().map_err(|e| e.to_string())?;
        let mut session = CtlServerSession::new(stream, peer);
        let _ = session
            .accept_hello(
                &ServerConfig::default(),
                "ses_0000000000000002".to_owned(),
                test_hello_snapshot(),
            )
            .map_err(|e| e.to_string())?;
        let mut raw = session.into_inner();
        let frame = read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        if let Envelope::Req { id, method, params } = frame
            && method == "register"
        {
            let svc = params
                .get("service_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let _ = tx2.send(svc);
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
        while !stop2.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    });

    // Must reconnect and re-register well under the 5 s backoff thanks to DirWatcher (EVFILT_VNODE).
    let reconnect_start = Instant::now();
    assert_eq!(reg_rx.recv_timeout(Duration::from_secs(3))?, "room");
    assert!(
        reconnect_start.elapsed() < Duration::from_secs(3),
        "DirWatcher should wake ctl_client well before 5s backoff"
    );

    server_stop.store(true, Ordering::Release);
    handle.stop();
    mock2.join().map_err(|_| "mock2 panicked")??;
    Ok(())
}

#[test]
fn end_to_end_update_drain_respects_active_session_guard_and_force_true()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("drn")?;
    let owod_sock = dir.path().join("owod.sock");

    let session_guard = SessionGuard::new();
    let active_call = session_guard.enter_call();
    let shutdown = Arc::new(AtomicBool::new(false));

    let sock_srv = owod_sock.clone();
    let mock_owod = thread::spawn(move || -> Result<(Value, Value), String> {
        let listener = CtlUnixListener::bind(&sock_srv).map_err(|e| e.to_string())?;
        let (stream, peer) = listener.accept_verified().map_err(|e| e.to_string())?;
        let mut session = CtlServerSession::new(stream, peer);
        let _ = session
            .accept_hello(
                &ServerConfig::default(),
                "ses_0000000000000003".to_owned(),
                test_hello_snapshot(),
            )
            .map_err(|e| e.to_string())?;
        let mut raw = session.into_inner();

        // Accept register frame first.
        let reg = read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())?;
        if let Envelope::Req { id, method, .. } = reg {
            assert_eq!(method, "register");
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

        // 1. Send update.drain with force=false while call is active -> must refuse.
        let mut p1 = Map::new();
        p1.insert("target_version".to_owned(), json!("0.2.0"));
        p1.insert("deadline_ms".to_owned(), json!(5000));
        p1.insert("force".to_owned(), json!(false));
        write_frame(
            &mut raw,
            &Envelope::Req {
                id: 2,
                method: "update.drain".to_owned(),
                params: p1,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        let r1 = match read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())? {
            Envelope::ResOk { id: 2, result } => Value::Object(result),
            other => return Err(format!("expected ResOk for drain #1, got {other:?}")),
        };

        // 2. Send update.drain with force=true while call is active -> must accept and drain.
        let mut p2 = Map::new();
        p2.insert("target_version".to_owned(), json!("0.2.0"));
        p2.insert("deadline_ms".to_owned(), json!(5000));
        p2.insert("force".to_owned(), json!(true));
        write_frame(
            &mut raw,
            &Envelope::Req {
                id: 4,
                method: "update.drain".to_owned(),
                params: p2,
            },
            MAX_FRAME_BYTES,
        )
        .map_err(|e| e.to_string())?;

        // Read optional update.readiness notification followed by ResOk(id=4).
        let mut r2 = Value::Null;
        for _ in 0..3 {
            match read_frame(&mut raw, MAX_FRAME_BYTES).map_err(|e| e.to_string())? {
                Envelope::Notify { method, .. } if method == "update.readiness" => continue,
                Envelope::ResOk { id: 4, result } => {
                    r2 = Value::Object(result);
                    break;
                }
                other => return Err(format!("unexpected frame during forced drain: {other:?}")),
            }
        }
        Ok((r1, r2))
    });

    assert!(wait_for_file(&owod_sock, Duration::from_secs(2)));

    let client_cfg = CtlClientConfig::new(owod_sock, None);
    let handle = CtlClientHandle::spawn(client_cfg, session_guard.clone(), Arc::clone(&shutdown))?;

    let (busy_res, forced_res) = mock_owod.join().map_err(|_| "mock_owod panicked")??;
    assert_eq!(busy_res.get("ready"), Some(&Value::Bool(false)));
    assert_eq!(
        busy_res.get("busy_reason"),
        Some(&Value::String(BUSY_REASON_ACTIVE_CALL.to_owned()))
    );

    assert_eq!(forced_res.get("ready"), Some(&Value::Bool(true)));
    assert_eq!(forced_res.get("exiting"), Some(&Value::Bool(true)));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !shutdown.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        shutdown.load(Ordering::Acquire),
        "forced update.drain must set daemon shutdown flag"
    );

    handle.stop();
    drop(active_call);
    Ok(())
}
