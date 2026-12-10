//! Integration tests for `[LIFE-03]` (`lifecycle.close_windows` and `lifecycle.quit`
//! ACK-before-exit + launchd `KeepAlive=false` socket preservation).

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use owo_ctl::{
    CAPABILITY_LIFECYCLE, ClientIdentity, CtlClient, CtlServerSession, CtlUnixListener, Envelope,
    ErrorCode, HelloParams, HelloSnapshot, MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, PROTOCOL_NAME,
    PROTOCOL_VERSION, PeerAuthPolicy, PeerRole, ServerConfig, ThemePreset, read_frame, write_frame,
};
use owo_room_core::config::{IngressMode, RoomConfig, write_atomic_0600};
use owo_room_server::heartbeat::WS_CLOSE_GOING_AWAY;
use owo_room_server::listener::{RoomServer, StartRoomParams};
use owo_roomd::control::{ControlListener, control_server_config};
use owo_roomd::ctl_manifest::{ROOM_CAPABILITIES, build_register_params};
use owo_roomd::daemon::SessionGuard;
use owo_roomd::mux_sync::{MuxSyncConfig, MuxSyncHandle};
use owo_roomd::service::{RoomServiceConfig, run_daemon, run_daemon_with_listener};
use serde_json::{Map, Value, json};
use tokio_tungstenite::tungstenite::Message as TungsteniteMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("or-life-{tag}-{}-{seq}", std::process::id()));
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
            instance_id: "lifecycle-integration-test".to_owned(),
        },
        capabilities: vec!["command.invoke".to_owned(), CAPABILITY_LIFECYCLE.to_owned()],
    }
}

fn obj(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[test]
fn lifecycle_capability_advertised_in_manifest_and_control_server_config()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(
        ROOM_CAPABILITIES.contains(&CAPABILITY_LIFECYCLE),
        "ROOM_CAPABILITIES must advertise '{CAPABILITY_LIFECYCLE}'"
    );

    let reg = build_register_params(None);
    assert!(
        reg.capabilities.iter().any(|c| c == CAPABILITY_LIFECYCLE),
        "register params must advertise '{CAPABILITY_LIFECYCLE}'"
    );

    let srv = control_server_config();
    assert!(
        srv.capabilities.iter().any(|c| c == CAPABILITY_LIFECYCLE),
        "control_server_config must advertise '{CAPABILITY_LIFECYCLE}'"
    );
    Ok(())
}

#[test]
fn lifecycle_close_windows_returns_zero_and_keeps_daemon_healthy()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("close")?;
    let sock = dir.path().join("c.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_daemon = Arc::clone(&shutdown);
    let svc_cfg = RoomServiceConfig::new(sock.clone(), cfg_path);
    let daemon_thread =
        thread::spawn(move || run_daemon(svc_cfg, shutdown_daemon, SessionGuard::new()));
    assert!(wait_for_file(&sock, Duration::from_secs(3)));

    let mut client = CtlClient::connect(&sock, Duration::from_secs(2))?;
    let hello_res = client.handshake(&test_hello_params())?;
    assert!(
        hello_res
            .capabilities
            .iter()
            .any(|c| c == CAPABILITY_LIFECYCLE),
        "control.sock hello must advertise '{CAPABILITY_LIFECYCLE}'"
    );

    // Valid all=true returns { closed_count: 0 }.
    let res_all = client.call("lifecycle.close_windows", obj(json!({ "all": true })))?;
    assert_eq!(res_all.get("closed_count"), Some(&json!(0)));

    // Valid surface="room" returns { closed_count: 0 }.
    let res_surface = client.call("lifecycle.close_windows", obj(json!({ "surface": "room" })))?;
    assert_eq!(res_surface.get("closed_count"), Some(&json!(0)));

    // Empty and conflicting params fail closed with INVALID_PARAMS.
    for bad in [
        json!({}),
        json!({ "all": false }),
        json!({ "surface": "room", "all": true }),
        json!({ "all": true, "extra": 1 }),
    ] {
        let err = client.call("lifecycle.close_windows", obj(bad));
        match err {
            Err(owo_ctl::CtlError::Remote(obj_err)) => {
                assert_eq!(obj_err.code, ErrorCode::InvalidParams);
            }
            other => return Err(format!("expected InvalidParams, got {other:?}").into()),
        }
    }

    // Daemon must still be alive and healthy after lifecycle.close_windows.
    let health = client.call("health.get", Map::new())?;
    assert_eq!(health.get("zero_idle_ports"), Some(&Value::Bool(true)));
    assert!(!shutdown.load(Ordering::Acquire));

    drop(client);
    shutdown.store(true, Ordering::Release);
    daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked")??;
    Ok(())
}

#[test]
fn lifecycle_quit_ack_before_exit_over_control_sock_with_active_ws_teardown()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("quit-ctl")?;
    let sock = dir.path().join("c.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let mut room_server = RoomServer::new();
    let local_addr = rt.block_on(room_server.start(StartRoomParams::loopback(
        4,
        IngressMode::Serve,
        "https://room.example.test",
    )))?;
    let room_id = room_server
        .session()
        .ok_or("active room session missing")?
        .room_id()
        .to_owned();
    let ws_url = format!("ws://{local_addr}/ws?room_id={room_id}");
    let mut ws_req = ws_url.into_client_request()?;
    ws_req
        .headers_mut()
        .insert("Origin", "https://room.example.test".parse()?);
    let (mut ws_client, _) = rt.block_on(tokio_tungstenite::connect_async(ws_req))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_daemon = Arc::clone(&shutdown);
    let guard = SessionGuard::new();
    let guard_daemon = guard.clone();
    let svc_cfg = RoomServiceConfig::new(sock.clone(), cfg_path);
    let daemon_exited = Arc::new(AtomicBool::new(false));
    let daemon_exited_bg = Arc::clone(&daemon_exited);

    let daemon_thread = thread::spawn(move || {
        let res = run_daemon(svc_cfg, shutdown_daemon, guard_daemon);
        daemon_exited_bg.store(true, Ordering::Release);
        res
    });
    assert!(wait_for_file(&sock, Duration::from_secs(3)));

    let mut client = CtlClient::connect(&sock, Duration::from_secs(2))?;
    let _ = client.handshake(&test_hello_params())?;

    // Start an active room via command.invoke so SessionGuard is engaged.
    let _ = client.call(
        "command.invoke",
        obj(json!({
            "command": "room.start_room",
            "arguments": { "private": true }
        })),
    )?;
    assert!(guard.has_active_call(), "active call should be tracked");

    // Invalid lifecycle.quit params must fail closed without exiting.
    for bad in [
        json!({ "deadline_ms": 100 }),
        json!({ "deadline_ms": 60_001 }),
        json!({ "reason": "" }),
        json!({ "unknown": true }),
    ] {
        let err = client.call("lifecycle.quit", obj(bad));
        match err {
            Err(owo_ctl::CtlError::Remote(obj_err)) => {
                assert_eq!(obj_err.code, ErrorCode::InvalidParams);
            }
            other => return Err(format!("expected InvalidParams, got {other:?}").into()),
        }
        assert!(
            !shutdown.load(Ordering::Acquire),
            "invalid lifecycle.quit must not trigger shutdown"
        );
    }

    // Valid lifecycle.quit MUST flush { accepted: true, exiting: true } before exit.
    let quit_res = client.call(
        "lifecycle.quit",
        obj(json!({ "reason": "user_quit", "deadline_ms": 5000 })),
    )?;
    assert_eq!(quit_res.get("accepted"), Some(&Value::Bool(true)));
    assert_eq!(quit_res.get("exiting"), Some(&Value::Bool(true)));

    drop(client);

    daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked")??;
    assert!(daemon_exited.load(Ordering::Acquire));
    assert!(
        !guard.has_active_call(),
        "active room call must be cleared during teardown"
    );

    // Tear down RoomServer after ACK + daemon exit and verify WebSocket Close 1001.
    rt.block_on(room_server.stop())?;
    let close_code = rt.block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, ws_client.next()).await {
                Ok(Some(Ok(TungsteniteMessage::Close(Some(frame))))) => {
                    return Some(u16::from(frame.code));
                }
                Ok(Some(Ok(_))) => continue,
                _ => return None,
            }
        }
    });
    assert_eq!(
        close_code,
        Some(WS_CLOSE_GOING_AWAY),
        "active WebSocket must receive RFC 6455 Close 1001 on room teardown"
    );
    Ok(())
}

#[test]
fn lifecycle_quit_and_close_windows_over_owod_sock_ack_before_exit()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("quit-owod")?;
    let owod_dir = dir.path().join("owod");
    let room_dir = dir.path().join("room");
    fs::create_dir_all(&owod_dir)?;
    fs::create_dir_all(&room_dir)?;
    let owod_sock = owod_dir.join("owod.sock");
    let ctl_sock = room_dir.join("c.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    let owod_listener = CtlUnixListener::bind(&owod_sock)?;
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();

    let owod_thread = thread::spawn(move || {
        let outcome: Result<(), String> = (|| {
            // `run_daemon` connects both `SpeakWatcher` (Client) and `CtlClientHandle` (Product).
            // Accept until we receive `owo-roomd`'s `PeerRole::Product` connection.
            let mut s = loop {
                let (stream, peer) = owod_listener
                    .accept_verified()
                    .map_err(|e| format!("accept: {e}"))?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| format!("read_timeout: {e}"))?;
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .map_err(|e| format!("write_timeout: {e}"))?;

                let mut session = CtlServerSession::new(stream, peer);
                let hello = session
                    .accept_hello(
                        &ServerConfig::default(),
                        "ses_0000000000000044".to_owned(),
                        test_hello_snapshot(),
                    )
                    .map_err(|e| format!("accept_hello: {e}"))?;
                // `SpeakWatcher` connects with `["state.watch"]` only; wait for `CtlClientHandle`.
                if hello.role != PeerRole::Product
                    || !hello.capabilities.iter().any(|c| c == "abilities.register")
                {
                    continue;
                }
                if !hello.capabilities.iter().any(|c| c == CAPABILITY_LIFECYCLE) {
                    return Err(format!(
                        "owod hello missing '{CAPABILITY_LIFECYCLE}': {:?}",
                        hello.capabilities
                    ));
                }
                break session.into_inner();
            };
            // Handle register + optional logging state.get / event.subscribe frames.
            let mut registered = false;
            for _ in 0..4 {
                let frame = read_frame(&mut s, MAX_FRAME_BYTES)
                    .map_err(|e| format!("read startup frame: {e}"))?;
                if let Envelope::Req { id, method, params } = frame {
                    if method == "register" {
                        let caps = params
                            .get("capabilities")
                            .and_then(Value::as_array)
                            .ok_or_else(|| "register missing capabilities".to_owned())?;
                        if !caps
                            .iter()
                            .any(|c| c.as_str() == Some(CAPABILITY_LIFECYCLE))
                        {
                            return Err(format!(
                                "register missing '{CAPABILITY_LIFECYCLE}': {caps:?}"
                            ));
                        }
                        registered = true;
                        let mut res = Map::new();
                        res.insert("registered".to_owned(), Value::Bool(true));
                        res.insert("service_id".to_owned(), Value::String("room".to_owned()));
                        write_frame(
                            &mut s,
                            &Envelope::ResOk { id, result: res },
                            MAX_FRAME_BYTES,
                        )
                        .map_err(|e| format!("write register ok: {e}"))?;
                    } else if method == "state.get" {
                        let mut res = Map::new();
                        res.insert("entries".to_owned(), Value::Array(Vec::new()));
                        write_frame(
                            &mut s,
                            &Envelope::ResOk { id, result: res },
                            MAX_FRAME_BYTES,
                        )
                        .map_err(|e| format!("write state.get ok: {e}"))?;
                    } else if method == "event.subscribe" {
                        let mut res = Map::new();
                        res.insert(
                            "subscribed".to_owned(),
                            Value::Array(vec![Value::String("logging.changed".to_owned())]),
                        );
                        write_frame(
                            &mut s,
                            &Envelope::ResOk { id, result: res },
                            MAX_FRAME_BYTES,
                        )
                        .map_err(|e| format!("write event.subscribe ok: {e}"))?;
                        break;
                    }
                }
            }
            if !registered {
                return Err("peer never sent register".to_owned());
            }

            // 1. Send lifecycle.close_windows -> expect { closed_count: 0 }.
            write_frame(
                &mut s,
                &Envelope::Req {
                    id: 2,
                    method: "lifecycle.close_windows".to_owned(),
                    params: obj(json!({ "all": true })),
                },
                MAX_FRAME_BYTES,
            )
            .map_err(|e| format!("send close_windows: {e}"))?;
            match read_frame(&mut s, MAX_FRAME_BYTES)
                .map_err(|e| format!("read close_windows res: {e}"))?
            {
                Envelope::ResOk { id: 2, result } => {
                    if result.get("closed_count") != Some(&json!(0)) {
                        return Err(format!("unexpected close_windows result: {result:?}"));
                    }
                }
                other => return Err(format!("unexpected close_windows reply: {other:?}")),
            }

            // 2. Start a room session via command.invoke.
            write_frame(
                &mut s,
                &Envelope::Req {
                    id: 4,
                    method: "command.invoke".to_owned(),
                    params: obj(json!({
                        "command": "room.start_room",
                        "arguments": { "private": true }
                    })),
                },
                MAX_FRAME_BYTES,
            )
            .map_err(|e| format!("send start_room: {e}"))?;
            match read_frame(&mut s, MAX_FRAME_BYTES)
                .map_err(|e| format!("read start_room res: {e}"))?
            {
                Envelope::ResOk { id: 4, .. } => {}
                other => return Err(format!("unexpected start_room reply: {other:?}")),
            }

            // 3. Send lifecycle.quit -> MUST receive { accepted: true, exiting: true } before EOF.
            write_frame(
                &mut s,
                &Envelope::Req {
                    id: 6,
                    method: "lifecycle.quit".to_owned(),
                    params: obj(json!({ "reason": "component_stop", "deadline_ms": 5000 })),
                },
                MAX_FRAME_BYTES,
            )
            .map_err(|e| format!("send lifecycle.quit: {e}"))?;
            match read_frame(&mut s, MAX_FRAME_BYTES)
                .map_err(|e| format!("read lifecycle.quit res: {e}"))?
            {
                Envelope::ResOk { id: 6, result } => {
                    if result.get("accepted") != Some(&Value::Bool(true))
                        || result.get("exiting") != Some(&Value::Bool(true))
                    {
                        return Err(format!("unexpected lifecycle.quit result: {result:?}"));
                    }
                }
                other => return Err(format!("unexpected lifecycle.quit reply: {other:?}")),
            }
            Ok(())
        })();
        let _ = done_tx.send(outcome);
    });

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_daemon = Arc::clone(&shutdown);
    let guard = SessionGuard::new();
    let guard_daemon = guard.clone();
    let mut svc_cfg = RoomServiceConfig::new(ctl_sock.clone(), cfg_path);
    svc_cfg.owod_socket_path = Some(owod_sock);

    let daemon_thread = thread::spawn(move || run_daemon(svc_cfg, shutdown_daemon, guard_daemon));

    let owod_outcome = done_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|e| format!("mock owod timed out: {e}"))?;
    owod_outcome.map_err(std::io::Error::other)?;
    owod_thread
        .join()
        .map_err(|_| "mock owod thread panicked")?;

    daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked")??;
    assert!(shutdown.load(Ordering::Acquire));
    assert!(
        !guard.has_active_call(),
        "active room call must be torn down on lifecycle.quit"
    );
    Ok(())
}

#[test]
fn lifecycle_quit_under_launchd_adoption_preserves_socket_and_exits_zero()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = ShortTempDir::new("launchd-sock")?;
    let sock = dir.path().join("control.sock");
    let cfg_path = dir.path().join("room.toml");
    write_atomic_0600(&cfg_path, &RoomConfig::default())?;

    // Simulate launchd binding the socket (0700 dir, SockPathMode=384 / 0600) before launching owo-roomd.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    let launchd_owned = UnixListener::bind(&sock)?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;
    let inode_before = fs::symlink_metadata(&sock)?.ino();
    let adopted_fd_listener = launchd_owned.try_clone()?;

    let listener =
        ControlListener::from_adopted_listener(adopted_fd_listener, PeerAuthPolicy::default());

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_daemon = Arc::clone(&shutdown);
    let svc_cfg = RoomServiceConfig::new(sock.clone(), cfg_path);
    let mux_sync = MuxSyncHandle::new(MuxSyncConfig::new(None));

    let daemon_thread = thread::spawn(move || {
        run_daemon_with_listener(
            svc_cfg,
            listener,
            shutdown_daemon,
            SessionGuard::new(),
            mux_sync,
        )
    });

    let mut client = CtlClient::connect(&sock, Duration::from_secs(2))?;
    let _ = client.handshake(&test_hello_params())?;
    let res = client.call("lifecycle.quit", obj(json!({ "reason": "launchd_stop" })))?;
    assert_eq!(res.get("accepted"), Some(&Value::Bool(true)));
    assert_eq!(res.get("exiting"), Some(&Value::Bool(true)));
    drop(client);

    // Daemon must exit cleanly (Ok(()) -> status 0).
    daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked")??;

    // Launchd-managed socket file MUST remain intact with the exact same inode.
    assert!(
        sock.exists(),
        "launchd-managed control.sock must NOT be unlinked on lifecycle.quit"
    );
    let inode_after = fs::symlink_metadata(&sock)?.ino();
    assert_eq!(
        inode_before, inode_after,
        "launchd-managed socket inode must be preserved across graceful exit"
    );
    drop(launchd_owned);
    Ok(())
}
