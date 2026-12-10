//! Integration tests for `OwO Mux` live session synchronization (`[ROOM-11]`).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_roomd::daemon::{SessionGuard, SignalWatcher};
use owo_roomd::mux_sync::{JSONRPC_INVALID_PARAMS, MuxSyncConfig, MuxSyncHandle};
use owo_roomd::room_state::{REC_SUBTITLE, RoomMuxSignals};
use owo_roomd::service::{RoomServiceConfig, run_daemon_with_mux};
use serde_json::{Map, Value, json};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("om-{tag}-{}-{seq}", std::process::id()));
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

#[derive(Debug, Clone)]
struct RecordedCall {
    tool: String,
    arguments: Map<String, Value>,
}

struct MockMuxServer {
    socket_path: PathBuf,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockMuxServer {
    fn start(socket_path: PathBuf, reject_indicator: bool) -> Result<Self, String> {
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let listener = UnixListener::bind(&socket_path).map_err(|e| e.to_string())?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;

        let calls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let calls_bg = Arc::clone(&calls);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut next_session_id: i64 = 100;
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        let read_ok = {
                            let mut reader = BufReader::new(&stream);
                            reader.read_line(&mut line).is_ok()
                        };
                        if !read_ok || line.trim().is_empty() {
                            continue;
                        }
                        let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
                            continue;
                        };
                        let id = req.get("id").and_then(Value::as_i64).unwrap_or(0);
                        let tool = req
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let args = req
                            .pointer("/params/arguments")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();

                        if let Ok(mut guard) = calls_bg.lock() {
                            guard.push(RecordedCall {
                                tool: tool.clone(),
                                arguments: args.clone(),
                            });
                        }

                        let resp = match tool.as_str() {
                            "register_external_app_session" => {
                                next_session_id += 1;
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "session_id": next_session_id,
                                        "adopted": false,
                                    }
                                })
                            }
                            "set_session_status" => {
                                if reject_indicator && args.contains_key("indicator") {
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": {
                                            "code": JSONRPC_INVALID_PARAMS,
                                            "message": "unknown parameter `indicator`",
                                        }
                                    })
                                } else {
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "ok": true }
                                    })
                                }
                            }
                            "release_external_app_session" => {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "session_id": args.get("session_id").cloned().unwrap_or(Value::Null),
                                        "released": true,
                                        "closed": true,
                                    }
                                })
                            }
                            _ => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32601,
                                    "message": "unknown tool",
                                }
                            }),
                        };

                        if let Ok(mut wire) = serde_json::to_vec(&resp) {
                            wire.push(b'\n');
                            let _ = stream.write_all(&wire);
                            let _ = stream.flush();
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            socket_path,
            calls,
            stop,
            handle: Some(handle),
        })
    }

    fn recorded_calls(&self) -> Result<Vec<RecordedCall>, String> {
        let guard = self
            .calls
            .lock()
            .map_err(|_| "mock calls lock poisoned".to_owned())?;
        Ok(guard.clone())
    }
}

impl Drop for MockMuxServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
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

#[test]
fn full_lifecycle_syncs_register_status_rec_ice_drop_and_release() -> Result<(), String> {
    let tmp = ShortTempDir::new("life").map_err(|e| e.to_string())?;
    let mux_sock = tmp.path().join("mux.sock");
    let server = MockMuxServer::start(mux_sock.clone(), false)?;

    let sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(mux_sock)));

    // 1. Room start -> register_external_app_session + initial running status.
    sync.on_room_started(
        "rm_demo_42",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(sync.is_registered());

    // 2. Guest knocking -> needs_attention.
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        guest_knocking: true,
        ..RoomMuxSignals::default()
    });

    // 3. Admitted -> running.
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        ..RoomMuxSignals::default()
    });

    // 4. Recording on -> "● REC · OwO Speak" + "indicator": "recording".
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        recording_active: true,
        ..RoomMuxSignals::default()
    });

    // 5. ICE drop -> error (while preserving REC subtitle + indicator).
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        ice_dropped: true,
        recording_active: true,
        ..RoomMuxSignals::default()
    });

    // 6. Room stop -> release_external_app_session.
    sync.on_room_stopped();
    assert!(!sync.is_registered());

    let calls = server.recorded_calls()?;
    assert_eq!(calls.len(), 7, "expected 7 RPC calls, got {calls:?}");

    // Call 0: register_external_app_session strictly with title + surface="room", no pid/bundle_id/app_name.
    assert_eq!(calls[0].tool, "register_external_app_session");
    assert_eq!(
        calls[0].arguments.get("title").and_then(Value::as_str),
        Some("OwO Room · rm_demo_42")
    );
    assert_eq!(
        calls[0].arguments.get("surface").and_then(Value::as_str),
        Some("room")
    );
    assert!(!calls[0].arguments.contains_key("pid"));
    assert!(!calls[0].arguments.contains_key("bundle_id"));
    assert!(!calls[0].arguments.contains_key("app_name"));

    // Call 1: initial running.
    assert_eq!(calls[1].tool, "set_session_status");
    assert_eq!(calls[1].arguments.get("session_id"), Some(&json!(101)));
    assert_eq!(
        calls[1].arguments.get("status").and_then(Value::as_str),
        Some("running")
    );
    assert_eq!(
        calls[1].arguments.get("indicator").and_then(Value::as_str),
        Some("none")
    );

    // Call 2: knocking -> needs_attention.
    assert_eq!(calls[2].tool, "set_session_status");
    assert_eq!(
        calls[2].arguments.get("status").and_then(Value::as_str),
        Some("needs_attention")
    );

    // Call 3: admitted -> running.
    assert_eq!(calls[3].tool, "set_session_status");
    assert_eq!(
        calls[3].arguments.get("status").and_then(Value::as_str),
        Some("running")
    );

    // Call 4: recording on -> REC subtitle + indicator="recording".
    assert_eq!(calls[4].tool, "set_session_status");
    assert_eq!(
        calls[4].arguments.get("status").and_then(Value::as_str),
        Some("running")
    );
    assert_eq!(
        calls[4].arguments.get("subtitle").and_then(Value::as_str),
        Some(REC_SUBTITLE)
    );
    assert_eq!(
        calls[4].arguments.get("indicator").and_then(Value::as_str),
        Some("recording")
    );

    // Call 5: ICE drop -> error.
    assert_eq!(calls[5].tool, "set_session_status");
    assert_eq!(
        calls[5].arguments.get("status").and_then(Value::as_str),
        Some("error")
    );
    assert_eq!(
        calls[5].arguments.get("subtitle").and_then(Value::as_str),
        Some(REC_SUBTITLE)
    );
    assert_eq!(
        calls[5].arguments.get("indicator").and_then(Value::as_str),
        Some("recording")
    );

    // Call 6: release_external_app_session.
    assert_eq!(calls[6].tool, "release_external_app_session");
    assert_eq!(calls[6].arguments.get("session_id"), Some(&json!(101)));
    Ok(())
}

#[test]
fn capability_downgrade_retries_without_indicator_and_remembers_for_session() -> Result<(), String>
{
    let tmp = ShortTempDir::new("down").map_err(|e| e.to_string())?;
    let mux_sock = tmp.path().join("mux.sock");
    let server = MockMuxServer::start(mux_sock.clone(), true)?;

    let sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(mux_sock)));
    sync.on_room_started(
        "rm_legacy_mux",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(sync.is_registered());
    assert!(sync.is_indicator_downgraded());

    // Subsequent recording update must omit `indicator` immediately (no second InvalidParams).
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        recording_active: true,
        ..RoomMuxSignals::default()
    });

    // Subsequent knocking update must also omit `indicator`.
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        guest_knocking: true,
        recording_active: true,
        ..RoomMuxSignals::default()
    });

    sync.on_room_stopped();

    let calls = server.recorded_calls()?;
    assert_eq!(calls.len(), 6, "expected 6 RPC calls, got {calls:?}");

    // 0: register
    assert_eq!(calls[0].tool, "register_external_app_session");
    // 1: initial set_session_status WITH indicator (rejected with -32602)
    assert_eq!(calls[1].tool, "set_session_status");
    assert!(calls[1].arguments.contains_key("indicator"));
    // 2: immediate retry WITHOUT indicator (succeeds)
    assert_eq!(calls[2].tool, "set_session_status");
    assert!(!calls[2].arguments.contains_key("indicator"));
    assert_eq!(
        calls[2].arguments.get("status").and_then(Value::as_str),
        Some("running")
    );
    // 3: recording update omits indicator on first try, still sends REC subtitle
    assert_eq!(calls[3].tool, "set_session_status");
    assert!(!calls[3].arguments.contains_key("indicator"));
    assert_eq!(
        calls[3].arguments.get("subtitle").and_then(Value::as_str),
        Some(REC_SUBTITLE)
    );
    // 4: knocking update omits indicator on first try
    assert_eq!(calls[4].tool, "set_session_status");
    assert!(!calls[4].arguments.contains_key("indicator"));
    assert_eq!(
        calls[4].arguments.get("status").and_then(Value::as_str),
        Some("needs_attention")
    );
    // 5: release
    assert_eq!(calls[5].tool, "release_external_app_session");
    Ok(())
}

#[test]
fn sigterm_during_active_room_sends_release_external_app_session_before_exit() -> Result<(), String>
{
    let tmp = ShortTempDir::new("sig").map_err(|e| e.to_string())?;
    let mux_sock = tmp.path().join("mux.sock");
    let ctrl_sock = tmp.path().join("room.sock");
    let cfg_path = tmp.path().join("room.toml");
    owo_room_core::config::write_atomic_0600(
        &cfg_path,
        &owo_room_core::config::RoomConfig::default(),
    )
    .map_err(|e| format!("write room.toml: {e}"))?;
    let server = MockMuxServer::start(mux_sock.clone(), false)?;

    let mux_sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(mux_sock.clone())));
    mux_sync.on_room_started(
        "rm_sigterm_live",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(mux_sync.is_registered());

    let shutdown = Arc::new(AtomicBool::new(false));
    let sig_watcher =
        SignalWatcher::start(Arc::clone(&shutdown)).map_err(|e| format!("SignalWatcher: {e}"))?;

    let mut svc_cfg = RoomServiceConfig::new(ctrl_sock.clone(), cfg_path);
    svc_cfg.explicit_socket = true;
    svc_cfg.explicit_config = true;
    svc_cfg.mux_socket_path = Some(mux_sock);

    let daemon_shutdown = Arc::clone(&shutdown);
    let daemon_mux = mux_sync.clone();
    let daemon_thread = thread::spawn(move || {
        run_daemon_with_mux(svc_cfg, daemon_shutdown, SessionGuard::new(), daemon_mux)
    });

    if !wait_for_file(&ctrl_sock, Duration::from_secs(3)) {
        shutdown.store(true, Ordering::Release);
        let _ = daemon_thread.join();
        sig_watcher.stop();
        return Err("owo-roomd control.sock did not appear".to_owned());
    }

    // Deliver a real process-directed OS SIGTERM; SignalWatcher's kqueue EVFILT_SIGNAL
    // handler flips `shutdown`, causing `run_daemon_with_mux` to exit and release Mux.
    // SAFETY: `SignalWatcher::start` installed `SIG_IGN` + `EVFILT_SIGNAL` for `SIGTERM`.
    let rc = unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
    if rc != 0 {
        shutdown.store(true, Ordering::Release);
        let _ = daemon_thread.join();
        sig_watcher.stop();
        return Err(format!(
            "libc::kill(getpid(), SIGTERM) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let daemon_res = daemon_thread
        .join()
        .map_err(|_| "daemon thread panicked".to_owned())?;
    sig_watcher.stop();
    daemon_res.map_err(|e| format!("run_daemon_with_mux failed: {e}"))?;

    assert!(!mux_sync.is_registered());
    let post_calls = server.recorded_calls()?;
    let reg = post_calls
        .iter()
        .find(|c| c.tool == "register_external_app_session")
        .ok_or_else(|| "missing register_external_app_session".to_owned())?;
    assert_eq!(
        reg.arguments.get("surface").and_then(Value::as_str),
        Some("room")
    );
    assert!(!reg.arguments.contains_key("pid"));
    assert!(!reg.arguments.contains_key("bundle_id"));
    assert!(!reg.arguments.contains_key("app_name"));

    let rel = post_calls
        .iter()
        .find(|c| c.tool == "release_external_app_session")
        .ok_or_else(|| {
            format!("missing release_external_app_session on SIGTERM: {post_calls:?}")
        })?;
    assert_eq!(rel.arguments.get("session_id"), Some(&json!(101)));
    Ok(())
}

#[test]
fn insecure_or_symlinked_mux_socket_is_rejected_fail_closed() -> Result<(), String> {
    let tmp = ShortTempDir::new("sec").map_err(|e| e.to_string())?;
    let real_sock = tmp.path().join("real.sock");
    let server = MockMuxServer::start(real_sock.clone(), false)?;

    // 1. Symlink pointing to a valid 0600 socket must be rejected.
    let sym_sock = tmp.path().join("sym.sock");
    symlink(&real_sock, &sym_sock).map_err(|e| e.to_string())?;
    let sym_sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(sym_sock)));
    sym_sync.on_room_started(
        "rm_sym",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(!sym_sync.is_registered());
    assert!(server.recorded_calls()?.is_empty());

    // 2. Group/world-accessible 0644 socket must be rejected.
    fs::set_permissions(&real_sock, fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;
    let perm_sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(real_sock)));
    perm_sync.on_room_started(
        "rm_perm",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(!perm_sync.is_registered());
    assert!(server.recorded_calls()?.is_empty());
    Ok(())
}
