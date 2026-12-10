//! Tier 2 End-to-End Integration Tests (`[ROOM-15]`) for Phase 1–2 (`v0.1.0`).
//!
//! Exercises the full Story A/B/C pipeline across live `owo-roomd` (`RoomService`,
//! `ControlRpcDispatcher`, `SpeakWatcher`, `MuxSyncHandle`) and live `RoomServer` /
//! `SignalingHub` WebSocket peers:
//! - `start_room` (Pillar 5 approval flow) -> knocking lobby -> Pillar 5 `admit_peer` ->
//!   multi-peer WebRTC SDP/ICE relay.
//! - `OwO Speak` `meeting_active` REC propagation to `OwO Mux` + privacy-safe WSS broadcast
//!   to all connected peers.
//! - `deny_peer` (`4003`) & `kick_peer` (`4008`) kill-switch revocation.
//! - `stop_room` tearing down listeners cleanly (`< 250ms`, WS Close `1001`) with zero idle
//!   open ports (`ZERO_IDLE_PORTS = true`).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use owo_ctl::{
    CtlServerSession, CtlUnixListener, Envelope, HelloSnapshot, ServerConfig, StateDeltaParams,
    StateEntry, StateWatchResult, SummaryState, ThemePreset, read_frame, write_frame,
};
use owo_room_core::approval::{AdmitApprovalStore, ApprovalId};
use owo_room_core::config::IngressMode;
use owo_room_core::lifecycle::RoomState;
use owo_room_core::peer::PeerRole;
use owo_room_core::token::decode_invite_url;
use owo_room_core::{REQUIRE_VISIBLE_REC_INDICATOR, ZERO_IDLE_PORTS};
use owo_room_server::heartbeat::WS_CLOSE_GOING_AWAY;
use owo_room_server::listener::{RoomServer, StartRoomParams};
use owo_room_server::rate_limit::RateLimitConfig;
use owo_room_server::signaling::{
    PeerLeaveReason, ServerMessage, WS_CLOSE_ADMISSION_DENIED, WS_CLOSE_KICKED,
};
use owo_roomd::control::{ControlListener, serve_control_connection};
use owo_roomd::control_rpc::ControlRpcDispatcher;
use owo_roomd::daemon::{ConnectionGate, SessionGuard};
use owo_roomd::mux_sync::{JSONRPC_INVALID_PARAMS, MuxSyncConfig, MuxSyncHandle};
use owo_roomd::room_state::{
    MuxSessionIndicator, MuxSessionStatus, REC_SUBTITLE, RoomMuxSignals, derive_mux_update,
};
use owo_roomd::service::RoomService;
use owo_roomd::speak_watcher::{
    RecordingStatusWire, SpeakWatcher, SpeakWatcherConfig, derive_owod_recording,
    parse_control_sock_event_line,
};
use serde_json::{Map, Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as ClientMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

static E2E_SEQ: AtomicU64 = AtomicU64::new(0);

struct ShortTempDir(PathBuf);

impl ShortTempDir {
    fn new(tag: &str) -> Result<Self, std::io::Error> {
        let seq = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("e2e-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&base)?;
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700))?;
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
struct MuxRecordedCall {
    tool: String,
    arguments: Map<String, Value>,
}

struct MockMuxServer {
    socket_path: PathBuf,
    calls: Arc<Mutex<Vec<MuxRecordedCall>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockMuxServer {
    fn start(socket_path: PathBuf) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let listener = UnixListener::bind(&socket_path)?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let calls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let calls_bg = Arc::clone(&calls);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut next_session_id: i64 = 400;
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
                            guard.push(MuxRecordedCall {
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
                                    "result": { "session_id": next_session_id, "adopted": false }
                                })
                            }
                            "set_session_status" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "ok": true }
                            }),
                            "release_external_app_session" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "released": true, "closed": true }
                            }),
                            _ => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "unknown tool" }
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

    fn recorded_calls(
        &self,
    ) -> Result<Vec<MuxRecordedCall>, Box<dyn std::error::Error + Send + Sync>> {
        let guard = self.calls.lock().map_err(|_| "mock mux lock poisoned")?;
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

struct MockSpeakControlServer {
    socket_path: PathBuf,
    event_tx: mpsc::Sender<String>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockSpeakControlServer {
    fn start(socket_path: PathBuf) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let listener = UnixListener::bind(&socket_path)?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let (event_tx, event_rx) = mpsc::channel::<String>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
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
                        if !read_ok || !line.contains("watch_events") {
                            continue;
                        }
                        // Acknowledge initial idle state.
                        let _ = stream.write_all(
                            b"{\"ok\":true,\"data\":{\"kind\":\"state_changed\",\"state\":{\"live_state\":\"idle\"}}}\n",
                        );
                        let _ = stream.flush();

                        while !stop_bg.load(Ordering::Acquire) {
                            match event_rx.recv_timeout(Duration::from_millis(25)) {
                                Ok(ev) => {
                                    if stream.write_all(ev.as_bytes()).is_err()
                                        || stream.write_all(b"\n").is_err()
                                        || stream.flush().is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            }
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
            event_tx,
            stop,
            handle: Some(handle),
        })
    }

    fn emit_line(&self, line: &str) -> TestResult {
        self.event_tx.send(line.to_owned())?;
        Ok(())
    }
}

impl Drop for MockSpeakControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

struct LiveControlPlane {
    socket_path: PathBuf,
    dispatcher: ControlRpcDispatcher,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LiveControlPlane {
    fn start(
        socket_path: PathBuf,
        approvals_dir: PathBuf,
        policy_path: PathBuf,
        mux_sync: MuxSyncHandle,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let session_guard = SessionGuard::new();
        let approvals = AdmitApprovalStore::with_fallback_dir(approvals_dir);
        let dispatcher =
            ControlRpcDispatcher::with_policy_path(session_guard.clone(), approvals, policy_path)
                .with_mux_sync(mux_sync);
        let shutdown = Arc::new(AtomicBool::new(false));
        let service = Arc::new(RoomService::with_dispatcher(
            session_guard,
            ConnectionGate::new(16),
            dispatcher.clone(),
            Arc::clone(&shutdown),
            None,
        ));

        let listener = ControlListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let svc_bg = Arc::clone(&service);
        let stop_bg = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept_verified() {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let s = Arc::clone(&svc_bg);
                        let sh = Arc::clone(&stop_bg);
                        workers.push(thread::spawn(move || {
                            let _ = serve_control_connection(
                                stream,
                                peer,
                                s.as_ref(),
                                sh.as_ref(),
                                Duration::from_secs(5),
                            );
                        }));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        Ok(Self {
            socket_path,
            dispatcher,
            shutdown,
            handle: Some(handle),
        })
    }
}

impl Drop for LiveControlPlane {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn rpc_roundtrip(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_vec(&req)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()?;

    let mut resp_line = String::new();
    let n = reader.read_line(&mut resp_line)?;
    assert!(n > 0, "unexpected EOF waiting for Service RPC v1 reply");
    Ok(serde_json::from_str(&resp_line)?)
}

async fn connect_ws(
    addr: SocketAddr,
    origin: &str,
    xff: Option<&str>,
    user_agent: Option<&str>,
) -> Result<WsStream, Box<dyn std::error::Error + Send + Sync>> {
    let mut req = format!("ws://{addr}/ws").into_client_request()?;
    req.headers_mut()
        .insert("Origin", HeaderValue::from_str(origin)?);
    if let Some(ip) = xff {
        req.headers_mut()
            .insert("X-Forwarded-For", HeaderValue::from_str(ip)?);
    }
    if let Some(ua) = user_agent {
        req.headers_mut()
            .insert("User-Agent", HeaderValue::from_str(ua)?);
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}

async fn send_json(ws: &mut WsStream, json_str: &str) -> TestResult {
    ws.send(ClientMsg::Text(json_str.to_owned().into())).await?;
    Ok(())
}

async fn recv_server_msg(
    ws: &mut WsStream,
) -> Result<(String, ServerMessage), Box<dyn std::error::Error + Send + Sync>> {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await?
        .ok_or("unexpected EOF waiting for server message")??;
    match frame {
        ClientMsg::Text(text) => {
            let parsed: ServerMessage = serde_json::from_str(text.as_str())?;
            Ok((text.to_string(), parsed))
        }
        other => Err(format!("expected Text frame, got {other:?}").into()),
    }
}

async fn recv_close_code(
    ws: &mut WsStream,
) -> Result<u16, Box<dyn std::error::Error + Send + Sync>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(2), ws.next()).await? {
            Some(Ok(ClientMsg::Close(Some(frame)))) => return Ok(frame.code.into()),
            Some(Ok(ClientMsg::Ping(_) | ClientMsg::Pong(_))) => continue,
            Some(Ok(other)) => return Err(format!("expected Close frame, got {other:?}").into()),
            Some(Err(e)) => return Err(e.into()),
            None => return Err("stream closed without CloseFrame".into()),
        }
    }
    Err("timed out waiting for CloseFrame".into())
}

fn e2e_server_params(max_peers: u8, origin: &str, approvals_dir: PathBuf) -> StartRoomParams {
    let mut params = StartRoomParams::loopback(max_peers, IngressMode::Serve, origin);
    params.rate_limit = RateLimitConfig {
        requests_per_window: 500,
        window: Duration::from_secs(60),
        burst: 500,
        max_tracked_ips: 4096,
    };
    params.max_concurrent_sockets = 64;
    params.approval_fallback_dir = Some(approvals_dir);
    params
}

// ============================================================================
// Story A/B/C Full Pipeline E2E Test
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_story_abc_start_knock_admit_relay_speak_rec_mux_and_zero_idle_stop() -> TestResult {
    const {
        assert!(ZERO_IDLE_PORTS);
        assert!(REQUIRE_VISIBLE_REC_INDICATOR);
    }

    let tmp = ShortTempDir::new("abc")?;
    let control_sock = tmp.path().join("control.sock");
    let mux_sock = tmp.path().join("mux.sock");
    let speak_sock = tmp.path().join("speak.sock");
    let approvals_dir = tmp.path().join("approvals");
    let server_approvals_dir = tmp.path().join("server-approvals");
    let policy_path = tmp.path().join("mcp-policy.toml");
    fs::write(
        &policy_path,
        "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
    )?;
    fs::set_permissions(&policy_path, fs::Permissions::from_mode(0o600))?;

    let mock_mux = MockMuxServer::start(mux_sock.clone())?;
    let mock_speak = MockSpeakControlServer::start(speak_sock.clone())?;
    let mux_sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(mux_sock)));
    let control = LiveControlPlane::start(
        control_sock.clone(),
        approvals_dir,
        policy_path,
        mux_sync.clone(),
    )?;

    // Start live SpeakWatcher pointed at mock speak/control.sock (owod absent).
    let speak_watcher = SpeakWatcher::start(SpeakWatcherConfig::new(None, Some(speak_sock)))?;
    let speak_rx = speak_watcher.subscribe();

    // 1. Control-plane `start_room` via Pillar 5 approval flow over live `control.sock`.
    let mut ctl_stream = UnixStream::connect(&control.socket_path)?;
    ctl_stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut ctl_reader = BufReader::new(ctl_stream.try_clone()?);

    let staged = rpc_roundtrip(
        &mut ctl_stream,
        &mut ctl_reader,
        1,
        "ctl/call",
        json!({
            "name": "start_room",
            "arguments": { "private": true, "max_peers": 4 },
            "transport": "mcp",
            "caller_id": "agent:e2e-host"
        }),
    )?;
    let approval_id_str = staged
        .pointer("/result/approval_id")
        .and_then(Value::as_str)
        .ok_or("missing start_room approval_id")?
        .to_owned();
    let start_approval_id = ApprovalId::parse(&approval_id_str)?;
    let (_, start_token) =
        control
            .dispatcher
            .confirm_approval(start_approval_id, "human:host", true)?;

    let started = rpc_roundtrip(
        &mut ctl_stream,
        &mut ctl_reader,
        2,
        "ctl/call",
        json!({
            "name": "start_room",
            "arguments": {
                "private": true,
                "max_peers": 4,
                "approval_id": approval_id_str,
                "approval_token": start_token.encode().as_str()
            },
            "transport": "mcp",
            "caller_id": "agent:e2e-host"
        }),
    )?;
    assert_eq!(
        started.pointer("/result/status").and_then(Value::as_str),
        Some("started")
    );
    assert!(
        mux_sync.is_registered(),
        "OwO Mux session must be registered on start_room"
    );

    // 2. Bind ephemeral RoomServer guest listener + verify fragment-only invite URL.
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    assert_eq!(server.state(), RoomState::Idle);
    assert!(server.local_addr().is_none());

    let addr = server
        .start(e2e_server_params(4, origin, server_approvals_dir))
        .await?;
    assert_eq!(server.state(), RoomState::Active);
    assert!(addr.ip().is_loopback());

    let session = server.session().ok_or("missing active room session")?;
    let invite_url = session.invite_url()?;
    let (decoded_id, decoded_payload) = decode_invite_url(invite_url.expose_secret())?;
    assert_eq!(decoded_id, session.room_id());
    assert_eq!(decoded_payload.host(), origin);

    let hub = server.signaling().ok_or("missing signaling hub")?.clone();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host seat token")?
        .encode();
    let cap_token = session.secrets().capability_token().encode();

    // 3. Host joins directly via HostSeatToken.
    let mut host_ws = connect_ws(addr, origin, Some("127.0.0.1"), Some("OwO-Host/1.0")).await?;
    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"host_join","host_seat_token":"{}","display_name":"Host"}}"#,
            host_token.as_str()
        ),
    )
    .await?;
    let (_, host_admitted) = recv_server_msg(&mut host_ws).await?;
    let host_id = match host_admitted {
        ServerMessage::Admitted { peer_id, .. } => peer_id,
        other => return Err(format!("expected Host Admitted, got {other:?}").into()),
    };

    // 4. Two remote guests knock -> LobbyWaiting (zero leak) -> Pillar 5 admit_peer.
    let mut alice_ws =
        connect_ws(addr, origin, Some("203.0.113.11"), Some("OwO-Guest/Alice")).await?;
    send_json(
        &mut alice_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Alice"}}"#,
            cap_token.as_str()
        ),
    )
    .await?;
    let (alice_raw, alice_lobby) = recv_server_msg(&mut alice_ws).await?;
    assert!(!alice_raw.contains("ice_servers"));
    assert!(!alice_raw.contains(&host_id.encode()));
    let (alice_id, alice_apr) = match alice_lobby {
        ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        } => (peer_id, approval_id),
        other => return Err(format!("expected Alice LobbyWaiting, got {other:?}").into()),
    };

    // Sync knocking state to OwO Mux -> needs_attention.
    mux_sync.sync_state(RoomMuxSignals {
        room_active: true,
        guest_knocking: true,
        ..RoomMuxSignals::default()
    });

    let admitted_alice = hub.admit_peer(alice_apr, Instant::now())?;
    assert_eq!(admitted_alice, alice_id);
    let (_, alice_adm) = recv_server_msg(&mut alice_ws).await?;
    assert!(matches!(alice_adm, ServerMessage::Admitted { .. }));
    let (_, host_sees_alice) = recv_server_msg(&mut host_ws).await?;
    assert!(matches!(
        host_sees_alice,
        ServerMessage::PeerJoined { ref peer } if peer.peer_id == alice_id && peer.role == PeerRole::Guest
    ));

    let mut bob_ws = connect_ws(addr, origin, Some("203.0.113.12"), Some("OwO-Guest/Bob")).await?;
    send_json(
        &mut bob_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Bob"}}"#,
            cap_token.as_str()
        ),
    )
    .await?;
    let (_, bob_lobby) = recv_server_msg(&mut bob_ws).await?;
    let (bob_id, bob_apr) = match bob_lobby {
        ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        } => (peer_id, approval_id),
        other => return Err(format!("expected Bob LobbyWaiting, got {other:?}").into()),
    };
    let admitted_bob = hub.admit_peer(bob_apr, Instant::now())?;
    assert_eq!(admitted_bob, bob_id);
    let (_, bob_adm) = recv_server_msg(&mut bob_ws).await?;
    match &bob_adm {
        ServerMessage::Admitted { peers, .. } => assert_eq!(peers.len(), 2),
        other => return Err(format!("expected Bob Admitted, got {other:?}").into()),
    }
    let (_, _) = recv_server_msg(&mut host_ws).await?; // PeerJoined(Bob)
    let (_, _) = recv_server_msg(&mut alice_ws).await?; // PeerJoined(Bob)

    // 5. Multi-peer SDP/ICE relay with server-stamped `from`.
    send_json(
        &mut alice_ws,
        &format!(
            r#"{{"type":"signal_offer","to":"{}","sdp":"v=0 alice-offer"}}"#,
            bob_id.encode()
        ),
    )
    .await?;
    let (_, bob_got_offer) = recv_server_msg(&mut bob_ws).await?;
    assert_eq!(
        bob_got_offer,
        ServerMessage::SignalOffer {
            from: alice_id,
            sdp: "v=0 alice-offer".to_owned(),
        }
    );

    send_json(
        &mut bob_ws,
        &format!(
            r#"{{"type":"signal_answer","to":"{}","sdp":"v=0 bob-answer"}}"#,
            alice_id.encode()
        ),
    )
    .await?;
    let (_, alice_got_answer) = recv_server_msg(&mut alice_ws).await?;
    assert_eq!(
        alice_got_answer,
        ServerMessage::SignalAnswer {
            from: bob_id,
            sdp: "v=0 bob-answer".to_owned(),
        }
    );

    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"signal_ice","to":"{}","candidate":"candidate:1 1 UDP 2122260223 192.0.2.1 54400 typ host","sdp_mid":"0","sdp_m_line_index":0}}"#,
            alice_id.encode()
        ),
    )
    .await?;
    let (_, alice_got_ice) = recv_server_msg(&mut alice_ws).await?;
    assert!(matches!(
        alice_got_ice,
        ServerMessage::SignalIce { from, .. } if from == host_id
    ));

    // 6. OwO Speak `meeting_active` REC propagation -> OwO Mux + WSS broadcast to all peers.
    // Wait without racing if SpeakWatcher already processed the initial idle event.
    if !speak_watcher.handle().state().speak_available {
        let _ = speak_rx.recv_timeout(Duration::from_secs(2));
    }
    mock_speak.emit_line(
        r#"{"ok":true,"data":{"kind":"meeting_state_changed","active":true,"transcript":"SECRET_TRANSCRIPT_MUST_NOT_LEAK","record_id":"rec_999"}}"#,
    )?;
    let rec_on_state = loop {
        let st = speak_rx.recv_timeout(Duration::from_secs(3))?;
        if st.recording {
            break st;
        }
    };
    assert!(rec_on_state.speak_available && rec_on_state.recording);

    // Propagate REC=true to both OwO Mux and SignalingHub WSS peers.
    mux_sync.sync_state(RoomMuxSignals {
        room_active: true,
        recording_active: rec_on_state.recording,
        ..RoomMuxSignals::default()
    });
    hub.set_recording_state(rec_on_state.recording);

    for (label, ws) in [
        ("host", &mut host_ws),
        ("alice", &mut alice_ws),
        ("bob", &mut bob_ws),
    ] {
        let (raw, msg) = recv_server_msg(ws).await?;
        assert_eq!(
            msg,
            ServerMessage::RecordingStatus { recording: true },
            "{label} expected RecordingStatus(true)"
        );
        // Zero transcript / PII / record_id leakage in wire frame.
        assert!(!raw.contains("SECRET_TRANSCRIPT"));
        assert!(!raw.contains("rec_999"));
        let parsed_val: Value = serde_json::from_str(&raw)?;
        assert_eq!(parsed_val.as_object().map(Map::len), Some(2));
    }

    // Now emit REC=false and confirm propagation clears both Mux and WSS peers.
    mock_speak
        .emit_line(r#"{"ok":true,"data":{"kind":"meeting_state_changed","active":false}}"#)?;
    let rec_off_state = loop {
        let st = speak_rx.recv_timeout(Duration::from_secs(3))?;
        if !st.recording {
            break st;
        }
    };
    mux_sync.sync_state(RoomMuxSignals {
        room_active: true,
        recording_active: rec_off_state.recording,
        ..RoomMuxSignals::default()
    });
    hub.set_recording_state(rec_off_state.recording);

    for ws in [&mut host_ws, &mut alice_ws, &mut bob_ws] {
        let (_, msg) = recv_server_msg(ws).await?;
        assert_eq!(msg, ServerMessage::RecordingStatus { recording: false });
    }

    // 7. `stop_room` (AllowSafety kill-switch) + RoomServer teardown -> zero idle ports.
    let stop_rpc = rpc_roundtrip(
        &mut ctl_stream,
        &mut ctl_reader,
        3,
        "ctl/call",
        json!({
            "name": "stop_room",
            "arguments": {},
            "transport": "mcp",
            "caller_id": "agent:e2e-host"
        }),
    )?;
    assert!(stop_rpc.get("error").is_none());
    assert!(
        !mux_sync.is_registered(),
        "OwO Mux session must be released on stop_room"
    );

    let stop_start = Instant::now();
    server.stop().await?;
    let teardown_elapsed = stop_start.elapsed();
    assert!(
        teardown_elapsed < Duration::from_millis(250),
        "teardown took {teardown_elapsed:?}, expected < 250ms"
    );
    assert_eq!(server.state(), RoomState::Idle);
    assert!(server.local_addr().is_none());

    // All connected peers receive WS Close 1001 (Going Away).
    for (label, ws) in [
        ("host", &mut host_ws),
        ("alice", &mut alice_ws),
        ("bob", &mut bob_ws),
    ] {
        let code = recv_close_code(ws).await?;
        assert_eq!(
            code, WS_CLOSE_GOING_AWAY,
            "{label} expected WS Close 1001 on stop_room"
        );
    }

    // Zero idle open TCP ports after stop_room.
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "ephemeral listener port must be closed and unreachable after stop_room"
    );

    // Verify OwO Mux received register, REC on/off status updates, and release.
    let mux_calls = mock_mux.recorded_calls()?;
    assert!(
        mux_calls.iter().any(|c| {
            c.tool == "register_external_app_session"
                && c.arguments.get("surface").and_then(Value::as_str) == Some("room")
                && !c.arguments.contains_key("pid")
                && !c.arguments.contains_key("bundle_id")
                && !c.arguments.contains_key("app_name")
        }),
        "expected compliant register_external_app_session call, got: {mux_calls:?}"
    );
    assert!(
        mux_calls.iter().any(|c| {
            c.tool == "set_session_status"
                && c.arguments.get("subtitle").and_then(Value::as_str) == Some(REC_SUBTITLE)
                && c.arguments.get("indicator").and_then(Value::as_str) == Some("recording")
        }),
        "expected REC set_session_status call, got: {mux_calls:?}"
    );
    assert!(
        mux_calls.iter().any(|c| {
            c.tool == "set_session_status"
                && c.arguments.get("subtitle").and_then(Value::as_str) == Some("")
                && c.arguments.get("indicator").and_then(Value::as_str) == Some("none")
        }),
        "expected cleared REC set_session_status call, got: {mux_calls:?}"
    );
    assert!(
        mux_calls
            .iter()
            .any(|c| c.tool == "release_external_app_session"),
        "expected release_external_app_session call, got: {mux_calls:?}"
    );

    speak_watcher.stop();
    Ok(())
}

// ============================================================================
// Story B/C: Deny (4003), Kick (4008) & Revoked Resume + owod state.watch REC
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_deny_kick_revocation_and_owod_speak_runtime_delta() -> TestResult {
    let tmp = ShortTempDir::new("kick")?;
    let origin = "https://room.tail1234.ts.net";
    let mut server = RoomServer::new();
    let addr = server
        .start(e2e_server_params(3, origin, tmp.path().join("approvals")))
        .await?;

    let hub = server.signaling().ok_or("missing signaling hub")?.clone();
    let host_token = server
        .host_seat_token()
        .ok_or("missing host seat token")?
        .encode();
    let cap_token = server
        .session()
        .ok_or("missing session")?
        .secrets()
        .capability_token()
        .encode();

    // Host joins.
    let mut host_ws = connect_ws(addr, origin, Some("127.0.0.1"), Some("OwO-Host/1.0")).await?;
    send_json(
        &mut host_ws,
        &format!(
            r#"{{"type":"host_join","host_seat_token":"{}","display_name":"Host"}}"#,
            host_token.as_str()
        ),
    )
    .await?;
    let (_, _) = recv_server_msg(&mut host_ws).await?;

    // Guest 1 knocks and is denied -> WS Close 4003.
    let mut denied_ws = connect_ws(addr, origin, Some("198.51.100.21"), Some("Guest/1")).await?;
    send_json(
        &mut denied_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Uninvited"}}"#,
            cap_token.as_str()
        ),
    )
    .await?;
    let (_, lobby_msg) = recv_server_msg(&mut denied_ws).await?;
    let denied_apr = match lobby_msg {
        ServerMessage::LobbyWaiting { approval_id, .. } => approval_id,
        other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
    };
    hub.deny_peer(denied_apr, Instant::now())?;
    assert_eq!(
        recv_close_code(&mut denied_ws).await?,
        WS_CLOSE_ADMISSION_DENIED
    );

    // Guest 2 knocks, is admitted, then kicked -> WS Close 4008 + PeerLeft(Kicked) + Resume rejected.
    let mut guest_ws = connect_ws(addr, origin, Some("198.51.100.22"), Some("Guest/2")).await?;
    send_json(
        &mut guest_ws,
        &format!(
            r#"{{"type":"knock","capability_token":"{}","display_name":"Charlie"}}"#,
            cap_token.as_str()
        ),
    )
    .await?;
    let (_, g2_lobby) = recv_server_msg(&mut guest_ws).await?;
    let (guest_id, g2_apr) = match g2_lobby {
        ServerMessage::LobbyWaiting {
            peer_id,
            approval_id,
        } => (peer_id, approval_id),
        other => return Err(format!("expected LobbyWaiting, got {other:?}").into()),
    };
    hub.admit_peer(g2_apr, Instant::now())?;
    let (_, g2_admit) = recv_server_msg(&mut guest_ws).await?;
    let guest_session_token = match &g2_admit {
        ServerMessage::Admitted { session_token, .. } => session_token.clone(),
        other => return Err(format!("expected Admitted, got {other:?}").into()),
    };
    let (_, _) = recv_server_msg(&mut host_ws).await?; // PeerJoined

    hub.kick_peer(guest_id)?;
    assert_eq!(recv_close_code(&mut guest_ws).await?, WS_CLOSE_KICKED);
    let (_, host_left) = recv_server_msg(&mut host_ws).await?;
    assert_eq!(
        host_left,
        ServerMessage::PeerLeft {
            peer_id: guest_id,
            reason: PeerLeaveReason::Kicked,
        }
    );

    // Attempting to resume with the revoked session_token fails closed with WS Close 4008.
    let mut resume_ws = connect_ws(addr, origin, Some("198.51.100.22"), Some("Guest/2")).await?;
    send_json(
        &mut resume_ws,
        &format!(r#"{{"type":"resume","session_token":"{guest_session_token}"}}"#),
    )
    .await?;
    assert_eq!(recv_close_code(&mut resume_ws).await?, WS_CLOSE_KICKED);

    // Verify owod.sock primary `state.watch` / `state.delta` `meeting_active` REC propagation.
    let owod_sock = tmp.path().join("owod.sock");
    let owod_listener = CtlUnixListener::bind(&owod_sock)?;
    let owod_stop = Arc::new(AtomicBool::new(false));
    let owod_stop_bg = Arc::clone(&owod_stop);
    let owod_thread = thread::spawn(move || {
        let cfg = ServerConfig::default();
        let snap = HelloSnapshot {
            theme_preset: ThemePreset::OwoBrass,
            config_rev: 0,
        };
        let Ok((stream, peer)) = owod_listener.accept_verified() else {
            return;
        };
        let mut session = CtlServerSession::new(stream, peer);
        if session
            .accept_hello(&cfg, "ses_000000000000000000000001".to_owned(), snap)
            .is_err()
        {
            return;
        }
        let max_frame = session.max_frame_bytes();
        let mut stream = session.into_inner();
        if let Ok(Envelope::Req { id, .. }) = read_frame(&mut stream, max_frame) {
            let mut initial_payload = Map::new();
            initial_payload.insert("meeting_active".to_owned(), Value::Bool(false));
            initial_payload.insert("dictating".to_owned(), Value::Bool(false));
            let watch_res = StateWatchResult {
                subscribed: true,
                snapshot: vec![StateEntry {
                    service_id: "speak".to_owned(),
                    key: "runtime".to_owned(),
                    summary_state: Some(SummaryState::Idle),
                    payload: initial_payload,
                    updated_at_unix_ms: 1,
                }],
            };
            if let Ok(Value::Object(res_map)) = serde_json::to_value(&watch_res) {
                let _ = write_frame(
                    &mut stream,
                    &Envelope::ResOk {
                        id,
                        result: res_map,
                    },
                    max_frame,
                );
            }

            thread::sleep(Duration::from_millis(30));
            let mut active_payload = Map::new();
            active_payload.insert("meeting_active".to_owned(), Value::Bool(true));
            active_payload.insert("dictating".to_owned(), Value::Bool(false));
            let delta = StateDeltaParams {
                service_id: "speak".to_owned(),
                key: "runtime".to_owned(),
                removed: false,
                summary_state: Some(SummaryState::Idle),
                payload: Some(active_payload),
                updated_at_unix_ms: 2,
            };
            if let Ok(Value::Object(delta_map)) = serde_json::to_value(&delta) {
                let _ = write_frame(
                    &mut stream,
                    &Envelope::Notify {
                        method: "state.delta".to_owned(),
                        seq: Some(1),
                        ts_ms: Some(2),
                        params: delta_map,
                    },
                    max_frame,
                );
            }
            while !owod_stop_bg.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(20));
            }
        }
    });

    let watcher = SpeakWatcher::start(SpeakWatcherConfig::new(Some(owod_sock), None))?;
    let handle = watcher.handle();
    let rx = watcher.subscribe();
    let observed = if handle.state().recording {
        handle.state()
    } else {
        loop {
            let st = rx.recv_timeout(Duration::from_secs(3))?;
            if st.recording {
                break st;
            }
        }
    };
    assert!(observed.speak_available && observed.recording);

    hub.set_recording_state(observed.recording);
    let (_, host_rec) = recv_server_msg(&mut host_ws).await?;
    assert_eq!(host_rec, ServerMessage::RecordingStatus { recording: true });

    watcher.stop();
    owod_stop.store(true, Ordering::Release);
    let _ = owod_thread.join();
    server.stop().await?;
    assert!(TcpStream::connect(addr).await.is_err());
    Ok(())
}

// ============================================================================
// Tier 3 Seeded Simulation Against Real Production REC & Mux Reducers / Sockets
// ============================================================================

#[test]
fn sim_real_speak_rec_flaps_and_mux_socket_restarts_under_fault_injection() -> TestResult {
    let seed: u64 = match std::env::var("OWO_SIM_SEED") {
        Ok(raw) => {
            let s = raw.trim();
            let parsed = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16)
            } else {
                s.parse::<u64>()
            };
            parsed.map_err(|e| format!("invalid OWO_SIM_SEED={s:?}: {e}"))?
        }
        Err(_) => 0x524F_4F4D_1500_0001,
    };
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    let mut next_u64 = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };

    // Part A: Drive real production REC parsers, wire serializer, and Mux status reducer over 500 seeded flaps.
    let live_states = [
        ("idle", false),
        ("meeting", true),
        ("listening", true),
        ("processing", true),
        ("transcribing", true),
        ("command_mode", true),
    ];
    for step in 0..500usize {
        let meeting_active = (next_u64() % 3) == 0;
        let dictating = (next_u64() % 4) == 0;
        let removed = (next_u64() % 7) == 0;

        let mut payload = Map::new();
        payload.insert("meeting_active".to_owned(), Value::Bool(meeting_active));
        payload.insert("dictating".to_owned(), Value::Bool(dictating));
        let rec = derive_owod_recording(Some(&payload), removed);
        let expected_rec = !removed && (meeting_active || dictating);
        assert_eq!(
            rec, expected_rec,
            "derive_owod_recording mismatch at step={step} seed=0x{seed:016x}"
        );

        let wire = RecordingStatusWire::new(rec).to_json_string()?;
        let parsed: Value = serde_json::from_str(&wire)?;
        assert_eq!(
            parsed.as_object().map(Map::len),
            Some(2),
            "RecordingStatusWire leaked extra keys at step={step} seed=0x{seed:016x}"
        );
        assert_eq!(
            parsed.get("recording").and_then(Value::as_bool),
            Some(rec),
            "RecordingStatusWire value mismatch at step={step} seed=0x{seed:016x}"
        );

        let (label, expected_live) = live_states[(next_u64() as usize) % live_states.len()];
        let ndjson = format!(
            r#"{{"ok":true,"data":{{"kind":"state_changed","state":{{"live_state":"{label}"}}}}}}"#
        );
        assert_eq!(
            parse_control_sock_event_line(&ndjson),
            Some(expected_live),
            "parse_control_sock_event_line mismatch for {label} at step={step} seed=0x{seed:016x}"
        );

        let room_active = (next_u64() % 5) != 0;
        let ice_dropped = (next_u64() % 8) == 0;
        let guest_knocking = (next_u64() % 4) == 0;
        let mux_update = derive_mux_update(&RoomMuxSignals {
            room_active,
            ice_dropped,
            guest_knocking,
            recording_active: rec,
            ..RoomMuxSignals::default()
        });
        if !room_active {
            assert_eq!(
                mux_update.status,
                MuxSessionStatus::Stopped,
                "inactive room must map to Stopped at step={step} seed=0x{seed:016x}"
            );
        } else if ice_dropped {
            assert_eq!(
                mux_update.status,
                MuxSessionStatus::Error,
                "ice_dropped must outrank knocking at step={step} seed=0x{seed:016x}"
            );
        }
        assert_eq!(
            mux_update.indicator == MuxSessionIndicator::Recording,
            rec,
            "Mux REC indicator mismatch at step={step} seed=0x{seed:016x}"
        );
        assert_eq!(
            mux_update.subtitle == REC_SUBTITLE,
            rec,
            "Mux REC subtitle mismatch at step={step} seed=0x{seed:016x}"
        );
    }

    // Part B: Drive real MuxSyncHandle across live socket restarts, bad permissions (0644),
    // and JSON-RPC -32602 indicator downgrade.
    let tmp = ShortTempDir::new("muxfault")?;
    let mux_sock = tmp.path().join("mux.sock");

    // 1. Healthy start -> register + REC update.
    let server1 = MockMuxServer::start(mux_sock.clone())?;
    let sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(mux_sock.clone())));
    sync.on_room_started(
        "rm_fault_1",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(
        sync.is_registered(),
        "expected initial registration seed=0x{seed:016x}"
    );
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        recording_active: true,
        ..RoomMuxSignals::default()
    });
    assert!(
        !server1.recorded_calls()?.is_empty(),
        "expected calls on server1 seed=0x{seed:016x}"
    );
    drop(server1); // Simulate mux socket crash/removal.

    // 2. While mux socket is down, sync degrades silently without panicking.
    sync.sync_state(RoomMuxSignals {
        room_active: true,
        guest_knocking: true,
        ..RoomMuxSignals::default()
    });

    // 3. Socket recreated with insecure 0644 permissions -> MuxSyncHandle fails closed (ignores).
    let bad_listener = UnixListener::bind(&mux_sock)?;
    fs::set_permissions(&mux_sock, fs::Permissions::from_mode(0o644))?;
    sync.on_room_started(
        "rm_fault_badperm",
        RoomMuxSignals {
            room_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(
        !sync.is_registered(),
        "non-0600 mux socket must be rejected fail-closed seed=0x{seed:016x}"
    );
    drop(bad_listener);
    let _ = fs::remove_file(&mux_sock);

    // 4. Socket recreated with 0600 returning JSON-RPC -32602 for `indicator` -> graceful downgrade.
    let downgrade_listener = UnixListener::bind(&mux_sock)?;
    fs::set_permissions(&mux_sock, fs::Permissions::from_mode(0o600))?;
    downgrade_listener.set_nonblocking(true)?;
    let dg_stop = Arc::new(AtomicBool::new(false));
    let dg_stop_bg = Arc::clone(&dg_stop);
    let dg_thread = thread::spawn(move || {
        while !dg_stop_bg.load(Ordering::Acquire) {
            if let Ok((mut stream, _)) = downgrade_listener.accept() {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_ok()
                    && let Ok(req) = serde_json::from_str::<Value>(line.trim())
                {
                    let id = req.get("id").and_then(Value::as_i64).unwrap_or(0);
                    let tool = req
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let args = req.pointer("/params/arguments").and_then(Value::as_object);
                    let resp = match tool {
                        "register_external_app_session" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "session_id": 777, "adopted": false }
                        }),
                        "set_session_status"
                            if args.is_some_and(|a| a.contains_key("indicator")) =>
                        {
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": JSONRPC_INVALID_PARAMS,
                                    "message": "unknown parameter indicator"
                                }
                            })
                        }
                        "set_session_status" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "ok": true }
                        }),
                        _ => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "released": true, "closed": true }
                        }),
                    };
                    if let Ok(mut wire) = serde_json::to_vec(&resp) {
                        wire.push(b'\n');
                        let _ = stream.write_all(&wire);
                        let _ = stream.flush();
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    sync.on_room_started(
        "rm_fault_restarted",
        RoomMuxSignals {
            room_active: true,
            recording_active: true,
            ..RoomMuxSignals::default()
        },
    );
    assert!(
        sync.is_registered(),
        "expected re-registration after healthy mux restart seed=0x{seed:016x}"
    );
    assert!(
        sync.is_indicator_downgraded(),
        "expected graceful indicator downgrade on -32602 seed=0x{seed:016x}"
    );
    sync.on_room_stopped();
    assert!(
        !sync.is_registered(),
        "expected clean release after stop seed=0x{seed:016x}"
    );

    dg_stop.store(true, Ordering::Release);
    let _ = dg_thread.join();
    Ok(())
}
