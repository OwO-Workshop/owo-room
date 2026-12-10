//! Live PTY + loopback WebSocket integration suite for `[ROOM-12]` Phase 3 Scoped Terminal
//! Co-Working (`pty_grants`, `pty_bridge`, `pty_audit`, `kill_switch`, `control_rpc`, `mux_sync`).

use std::fs;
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
use owo_room_core::approval::{AdmitApprovalStore, ApprovalId};
use owo_roomd::control_rpc::ControlRpcDispatcher;
use owo_roomd::daemon::SessionGuard;
use owo_roomd::kill_switch::{KILL_SWITCH_SLA, KillSwitch};
use owo_roomd::mux_sync::{MuxSyncConfig, MuxSyncHandle};
use owo_roomd::policy::{CallerContext, ClaimedActor, RoomPolicy};
use owo_roomd::pty_audit::{PTY_AUDIT_FILENAME, PtyAuditLogger};
use owo_roomd::pty_bridge::{
    PEER_ID_HEADER, PtyBridgeState, ServerPtyFrame, UNIFORM_FORBIDDEN_BODY,
    WS_CLOSE_POLICY_VIOLATION, build_pty_router,
};
use owo_roomd::pty_grants::{PtyGrantRequest, PtyGrantStore, PtyMode};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{Mutex, broadcast};
use tokio_tungstenite::tungstenite::Message as ClientWsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_dir(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    // Keep Unix socket path short (< 103 bytes SUN_LEN on macOS).
    let dir = std::env::temp_dir().join(format!(
        "or12-{tag}-{}-{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// Real local macOS PTY pair (`openpty`) with `TIOCGWINSZ` / `TIOCSWINSZ` inspection.
struct LivePtyPair {
    master: OwnedFd,
    _slave: OwnedFd,
}

impl LivePtyPair {
    fn open(cols: u16, rows: u16) -> Result<Self, std::io::Error> {
        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let mut ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `openpty` writes valid file descriptors into `master_fd`/`slave_fd`
        // when returning 0, using optional `ws` for initial window size.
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
        // SAFETY: `master_fd` and `slave_fd` were freshly opened by `openpty`.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };

        // Configure master fd non-blocking for async reading in the mock mux loop.
        // SAFETY: `fcntl` F_GETFL/F_SETFL on an owned valid descriptor.
        unsafe {
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        Ok(Self {
            master,
            _slave: slave,
        })
    }

    fn get_winsize(&self) -> Result<(u16, u16), std::io::Error> {
        // SAFETY: `libc::winsize` is a plain C struct of `u16` scalars; all-zero bytes is valid.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `master` is a valid PTY fd and `ws` is a valid mutable `libc::winsize`.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((ws.ws_col, ws.ws_row))
    }

    fn set_winsize(&self, cols: u16, rows: u16) -> Result<(), std::io::Error> {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `master` is a valid PTY fd and `ws` is a valid `libc::winsize`.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn write_master(&self, bytes: &[u8]) -> Result<usize, std::io::Error> {
        // SAFETY: `master` is valid and `bytes` is a valid readable slice.
        let n = unsafe {
            libc::write(
                self.master.as_raw_fd(),
                bytes.as_ptr().cast::<libc::c_void>(),
                bytes.len(),
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        usize::try_from(n).map_err(|_| std::io::Error::other("negative write"))
    }

    fn read_master_nonblocking(&self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        // SAFETY: `master` is valid and `buf` is a valid writable slice.
        let n = unsafe {
            libc::read(
                self.master.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        usize::try_from(n).map_err(|_| std::io::Error::other("negative read"))
    }
}

struct MockMuxState {
    pty: Arc<LivePtyPair>,
    received_stdin_bytes: AtomicUsize,
    attach_requests: Mutex<Vec<Value>>,
    host_resize_tx: broadcast::Sender<(u16, u16)>,
}

async fn spawn_mock_mux_server(
    sock_path: &Path,
    pty: Arc<LivePtyPair>,
) -> Result<(Arc<MockMuxState>, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>> {
    let listener = UnixListener::bind(sock_path)?;
    fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))?;
    let (host_resize_tx, _) = broadcast::channel(16);
    let state = Arc::new(MockMuxState {
        pty,
        received_stdin_bytes: AtomicUsize::new(0),
        attach_requests: Mutex::new(Vec::new()),
        host_resize_tx,
    });
    let state_clone = Arc::clone(&state);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&state_clone);
            tokio::spawn(async move {
                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half);
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let Ok(req) = serde_json::from_str::<Value>(first_line.trim()) else {
                    return;
                };
                if req.get("method").and_then(Value::as_str) != Some("ctl/pty_stream_attach") {
                    return;
                }
                let mut mode = req
                    .get("params")
                    .and_then(|p| p.get("mode"))
                    .and_then(Value::as_str)
                    .unwrap_or("watch")
                    .to_owned();
                st.attach_requests.lock().await.push(req);

                let (cols, rows) = st.pty.get_winsize().unwrap_or((80, 24));
                let init_resize =
                    format!("{{\"type\":\"resize\",\"cols\":{cols},\"rows\":{rows}}}\n");
                if write_half.write_all(init_resize.as_bytes()).await.is_err() {
                    return;
                }
                let _ = write_half.flush().await;

                let mut resize_rx = st.host_resize_tx.subscribe();
                let mut poll_tick = tokio::time::interval(Duration::from_millis(5));
                let mut pty_buf = [0u8; 4096];
                let mut line_buf = String::new();

                loop {
                    tokio::select! {
                        Ok((new_cols, new_rows)) = resize_rx.recv() => {
                            let frame = format!("{{\"type\":\"resize\",\"cols\":{new_cols},\"rows\":{new_rows}}}\n");
                            if write_half.write_all(frame.as_bytes()).await.is_err() {
                                break;
                            }
                            let _ = write_half.flush().await;
                        }
                        _ = poll_tick.tick() => {
                            if let Ok(n) = st.pty.read_master_nonblocking(&mut pty_buf)
                                && n > 0
                            {
                                let encoded = BASE64_STANDARD.encode(&pty_buf[..n]);
                                let frame = format!("{{\"type\":\"output\",\"data\":\"{encoded}\"}}\n");
                                if write_half.write_all(frame.as_bytes()).await.is_err() {
                                    break;
                                }
                                let _ = write_half.flush().await;
                            }
                        }
                        res = reader.read_line(&mut line_buf) => {
                            match res {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let line = std::mem::take(&mut line_buf);
                                    let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                                        continue;
                                    };
                                    if val.get("method").and_then(Value::as_str) == Some("ctl/pty_stream_attach") {
                                        if let Some(new_mode) = val
                                            .get("params")
                                            .and_then(|p| p.get("mode"))
                                            .and_then(Value::as_str)
                                        {
                                            mode = new_mode.to_owned();
                                        }
                                        st.attach_requests.lock().await.push(val);
                                    } else if val.get("type").and_then(Value::as_str) == Some("stdin")
                                        && let Some(encoded) = val.get("data").and_then(Value::as_str)
                                        && let Ok(bytes) = BASE64_STANDARD.decode(encoded.as_bytes())
                                    {
                                        st.received_stdin_bytes.fetch_add(bytes.len(), Ordering::SeqCst);
                                        if mode == "drive" {
                                            let _ = st.pty.write_master(&bytes);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    });
    Ok((state, task))
}

async fn spawn_bridge_server(
    grants: Arc<PtyGrantStore>,
    kill_switch: Arc<KillSwitch>,
    audit: Option<Arc<PtyAuditLogger>>,
    mux_sock: PathBuf,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>> {
    let state = PtyBridgeState::new(grants, kill_switch, audit, mux_sock)
        .with_mux_peer_policy(PeerAuthPolicy::default());
    let app = build_pty_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

async fn connect_pty_ws(
    addr: std::net::SocketAddr,
    session_id: u64,
    peer_id: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let url = format!("ws://{addr}/ws/pty/{session_id}");
    let mut req = url.into_client_request()?;
    if let Ok(val) = peer_id.parse() {
        req.headers_mut().insert(PEER_ID_HEADER, val);
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    Ok(ws)
}

async fn raw_http_ws_attempt(
    addr: std::net::SocketAddr,
    session_id: u64,
    peer_id: Option<&str>,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let peer_hdr = peer_id.map_or_else(String::new, |p| format!("X-OwO-Peer-Id: {p}\r\n"));
    let req = format!(
        "GET /ws/pty/{session_id} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\
         {peer_hdr}\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut raw)).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map_or_else(String::new, |(_, b)| b.to_owned());
    Ok((status, body))
}

#[tokio::test]
async fn unauthorized_handshake_returns_uniform_403_no_existence_oracle() -> TestResult {
    let dir = unique_dir("403")?;
    let mux_sock = dir.join("mux.sock");
    let pty = Arc::new(LivePtyPair::open(80, 24)?);
    let (_mux, mux_task) = spawn_mock_mux_server(&mux_sock, pty).await?;

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let (addr, server_task) = spawn_bridge_server(grants, ks, None, mux_sock).await?;

    let (status_existing, body_existing) =
        raw_http_ws_attempt(addr, 42, Some("ungranted-peer")).await?;
    let (status_nonexistent, body_nonexistent) =
        raw_http_ws_attempt(addr, 999_999, Some("ungranted-peer")).await?;
    let (status_missing_peer, body_missing_peer) = raw_http_ws_attempt(addr, 42, None).await?;

    assert_eq!(status_existing, 403);
    assert_eq!(status_nonexistent, 403);
    assert_eq!(status_missing_peer, 403);
    assert_eq!(body_existing, UNIFORM_FORBIDDEN_BODY);
    assert_eq!(body_existing, body_nonexistent);
    assert_eq!(body_existing, body_missing_peer);

    server_task.abort();
    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn watch_mode_drops_stdin_at_socket_boundary_audits_and_closes_1008_on_3rd_violation()
-> TestResult {
    let dir = unique_dir("watch")?;
    let mux_sock = dir.join("mux.sock");
    let audit_path = dir.join(PTY_AUDIT_FILENAME);
    let pty = Arc::new(LivePtyPair::open(80, 24)?);
    let (mux, mux_task) = spawn_mock_mux_server(&mux_sock, pty).await?;

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let audit = Arc::new(PtyAuditLogger::open_at(&audit_path)?);
    let sid = NonZeroU64::new(42).ok_or("non-zero")?;
    let apr = ApprovalId::parse("apr_10000000000000000000000000000001")?;
    let _ = grants.issue_grant(
        PtyGrantRequest {
            peer_id: "peer-watch".to_owned(),
            mux_session_id: sid,
            mode: PtyMode::Watch,
            ttl: Duration::from_secs(300),
            approval_id: apr,
            peer_label: Some("Watcher".to_owned()),
        },
        Instant::now(),
    )?;

    let (addr, server_task) = spawn_bridge_server(
        Arc::clone(&grants),
        Arc::clone(&ks),
        Some(Arc::clone(&audit)),
        mux_sock,
    )
    .await?;

    let mut ws = connect_pty_ws(addr, 42, "peer-watch").await?;

    // Expect initial authoritative resize frame from mock mux.
    let first = ws
        .next()
        .await
        .ok_or("expected initial resize")??
        .into_text()?;
    let init_frame: ServerPtyFrame = serde_json::from_str(&first)?;
    assert_eq!(init_frame, ServerPtyFrame::Resize { cols: 80, rows: 24 });

    // Client-initiated upgrade_to_drive is hard-rejected.
    ws.send(ClientWsMsg::Text(r#"{"type":"upgrade_to_drive"}"#.into()))
        .await?;
    let upg_resp = ws.next().await.ok_or("expected error")??.into_text()?;
    let upg_frame: ServerPtyFrame = serde_json::from_str(&upg_resp)?;
    assert!(matches!(
        upg_frame,
        ServerPtyFrame::Error { code, .. } if code == "upgrade_forbidden"
    ));

    // Send 3 stdin frames in Watch mode -> 1st & 2nd return stdin_forbidden, 3rd closes with 1008.
    let payload = BASE64_STANDARD.encode(b"rm -rf /\n");
    let stdin_msg = format!(r#"{{"type":"stdin","data":"{payload}"}}"#);
    ws.send(ClientWsMsg::Text(stdin_msg.clone().into())).await?;
    let r1 = ws.next().await.ok_or("expected err 1")??.into_text()?;
    assert!(r1.contains("stdin_forbidden"));

    ws.send(ClientWsMsg::Binary(b"ls\n".to_vec().into()))
        .await?;
    let r2 = ws.next().await.ok_or("expected err 2")??.into_text()?;
    assert!(r2.contains("stdin_forbidden"));

    ws.send(ClientWsMsg::Text(stdin_msg.into())).await?;
    let close_msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await?
        .ok_or("expected close frame")??;
    match close_msg {
        ClientWsMsg::Close(Some(frame)) => {
            assert_eq!(u16::from(frame.code), WS_CLOSE_POLICY_VIOLATION);
        }
        other => return Err(format!("expected Close(1008), got {other:?}").into()),
    }

    // Zero bytes ever reached the mock mux / PTY!
    assert_eq!(mux.received_stdin_bytes.load(Ordering::SeqCst), 0);

    // Verify 3 watch_stdin_violation entries in 0600 pty-audit.jsonl.
    let meta = fs::metadata(&audit_path)?;
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let raw_audit = fs::read_to_string(&audit_path)?;
    let violations: Vec<Value> = raw_audit
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("event").and_then(Value::as_str) == Some("watch_stdin_violation"))
        .collect();
    assert_eq!(violations.len(), 3);
    assert!(!raw_audit.contains("rm -rf"));

    server_task.abort();
    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn drive_mode_io_watch_to_drive_elevation_and_host_owned_resize() -> TestResult {
    let dir = unique_dir("drive")?;
    let mux_sock = dir.join("mux.sock");
    let audit_path = dir.join(PTY_AUDIT_FILENAME);
    let pty = Arc::new(LivePtyPair::open(80, 24)?);
    let (mux, mux_task) = spawn_mock_mux_server(&mux_sock, Arc::clone(&pty)).await?;

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let audit = Arc::new(PtyAuditLogger::open_at(&audit_path)?);
    let sid = NonZeroU64::new(77).ok_or("non-zero")?;
    let watch_apr = ApprovalId::parse("apr_20000000000000000000000000000001")?;
    let drive_apr = ApprovalId::parse("apr_20000000000000000000000000000002")?;

    let _ = grants.issue_grant(
        PtyGrantRequest {
            peer_id: "peer-driver".to_owned(),
            mux_session_id: sid,
            mode: PtyMode::Watch,
            ttl: Duration::from_secs(300),
            approval_id: watch_apr,
            peer_label: Some("Driver".to_owned()),
        },
        Instant::now(),
    )?;

    let (addr, server_task) = spawn_bridge_server(
        Arc::clone(&grants),
        Arc::clone(&ks),
        Some(Arc::clone(&audit)),
        mux_sock,
    )
    .await?;

    let mut ws = connect_pty_ws(addr, 77, "peer-driver").await?;

    // 1. Initial (cols, rows) propagation from OwO Mux.
    let init_txt = ws.next().await.ok_or("init resize")??.into_text()?;
    assert_eq!(
        serde_json::from_str::<ServerPtyFrame>(&init_txt)?,
        ServerPtyFrame::Resize { cols: 80, rows: 24 }
    );

    // 2. Peer resize request is rejected and host PTY TIOCGWINSZ stays unchanged.
    ws.send(ClientWsMsg::Text(
        r#"{"type":"resize","cols":200,"rows":60}"#.into(),
    ))
    .await?;
    let rsz_err = ws.next().await.ok_or("resize err")??.into_text()?;
    assert!(rsz_err.contains("resize_forbidden"));
    assert_eq!(pty.get_winsize()?, (80, 24));

    // 3. Host-initiated PTY resize propagates to connected peer.
    pty.set_winsize(132, 43)?;
    let _ = mux.host_resize_tx.send((132, 43));
    let host_rsz = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await?
        .ok_or("host resize")??
        .into_text()?;
    assert_eq!(
        serde_json::from_str::<ServerPtyFrame>(&host_rsz)?,
        ServerPtyFrame::Resize {
            cols: 132,
            rows: 43
        }
    );

    // 4. Host-initiated Watch -> Drive elevation swaps grant, upgrades mux/control.sock, and pushes grant_updated.
    let elevated = grants.elevate_to_drive(
        "peer-driver",
        sid,
        Duration::from_secs(600),
        drive_apr,
        Instant::now(),
    )?;
    let upd_txt = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await?
        .ok_or("grant_updated")??
        .into_text()?;
    let upd_frame: ServerPtyFrame = serde_json::from_str(&upd_txt)?;
    assert_eq!(
        upd_frame,
        ServerPtyFrame::GrantUpdated {
            mode: PtyMode::Drive,
            expires_at_unix_ms: elevated.expires_at_unix_ms,
        }
    );

    // Confirm mock mux received both initial attach (watch) and in-band elevation (drive).
    let wait_deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < wait_deadline && mux.attach_requests.lock().await.len() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let attaches = mux.attach_requests.lock().await;
    assert_eq!(attaches.len(), 2);
    assert_eq!(attaches[0]["params"]["mode"], "watch");
    assert_eq!(attaches[1]["params"]["mode"], "drive");
    assert_eq!(attaches[1]["params"]["approval_id"], drive_apr.to_string());
    drop(attaches);

    // 5. Send stdin in Drive mode -> round-trip echo from live PTY + drive_stdin_bytes audited.
    let secret_cmd = b"echo-live-pty\n";
    let encoded_stdin = BASE64_STANDARD.encode(secret_cmd);
    ws.send(ClientWsMsg::Text(
        format!(r#"{{"type":"stdin","data":"{encoded_stdin}"}}"#).into(),
    ))
    .await?;

    let mut echoed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !String::from_utf8_lossy(&echoed).contains("echo-live-pty") {
        if let Ok(Some(Ok(ClientWsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(300), ws.next()).await
            && let Ok(ServerPtyFrame::Output { data }) =
                serde_json::from_str::<ServerPtyFrame>(&txt)
            && let Ok(bytes) = BASE64_STANDARD.decode(data.as_bytes())
        {
            echoed.extend_from_slice(&bytes);
        }
    }
    assert!(
        String::from_utf8_lossy(&echoed).contains("echo-live-pty"),
        "expected live PTY echo, got {:?}",
        String::from_utf8_lossy(&echoed)
    );

    let raw_audit = fs::read_to_string(&audit_path)?;
    assert!(raw_audit.contains("drive_stdin_bytes"));
    assert!(!raw_audit.contains("echo-live-pty"));

    server_task.abort();
    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_plane_share_list_revoke_and_mux_status_transitions() -> TestResult {
    let dir = unique_dir("rpc")?;
    let mux_sock = dir.join("mux-status.sock");
    let received_statuses = Arc::new(Mutex::new(Vec::<String>::new()));
    let statuses_clone = Arc::clone(&received_statuses);

    // Minimal mock OwO Mux control socket recording set_session_status calls.
    let listener = UnixListener::bind(&mux_sock)?;
    fs::set_permissions(&mux_sock, fs::Permissions::from_mode(0o600))?;
    let mux_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&statuses_clone);
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                    return;
                };
                let id = val.get("id").cloned().unwrap_or(json!(1));
                let name = val
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let resp = match name {
                    "register_external_app_session" => {
                        json!({"jsonrpc":"2.0","id":id,"result":{"session_id":99}})
                    }
                    "set_session_status" => {
                        if let Some(status) = val
                            .get("params")
                            .and_then(|p| p.get("arguments"))
                            .and_then(|a| a.get("status"))
                            .and_then(Value::as_str)
                        {
                            st.lock().await.push(status.to_owned());
                        }
                        json!({"jsonrpc":"2.0","id":id,"result":{"ok":true}})
                    }
                    _ => json!({"jsonrpc":"2.0","id":id,"result":{"ok":true}}),
                };
                let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                let _ = w.flush().await;
            });
        }
    });

    let mux_cfg = MuxSyncConfig::new(Some(mux_sock));
    let mux_sync = MuxSyncHandle::new(mux_cfg);

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let prompt_policy =
        RoomPolicy::parse_toml("schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n")?;
    let dispatcher = ControlRpcDispatcher::new(
        SessionGuard::new(),
        AdmitApprovalStore::new(),
        prompt_policy,
    )
    .with_mux_sync(mux_sync)
    .with_pty_grants(Arc::clone(&grants))
    .with_kill_switch(Arc::clone(&ks));

    let human = CallerContext::direct("host-human", ClaimedActor::Human);

    // Helper to execute a PromptUser Pillar 5 action via stage -> confirm -> invoke.
    let run_approved = |action: &str,
                        mut params: Map<String, Value>|
     -> Result<Map<String, Value>, Box<dyn std::error::Error>> {
        let staged = dispatcher.call_action(action, params.clone(), &human)?;
        let apr_id_str = staged
            .get("approval_id")
            .and_then(Value::as_str)
            .ok_or("missing staged approval_id")?;
        let apr_id = ApprovalId::parse(apr_id_str)?;
        let (_card, token) = dispatcher.confirm_approval(apr_id, "host-operator", true)?;
        params.insert("approval_id".to_owned(), json!(apr_id.to_string()));
        params.insert("approval_token".to_owned(), json!(token.encode().as_str()));
        Ok(dispatcher.call_action(action, params, &human)?)
    };

    // Start room -> running
    let _ = run_approved("owo_room_start_room", Map::new())?;

    // Share terminal in Watch mode -> needs_attention
    let mut watch_params = Map::new();
    watch_params.insert("pane_id".to_owned(), json!("42"));
    watch_params.insert("peer_id".to_owned(), json!("peer-1"));
    watch_params.insert("mode".to_owned(), json!("watch"));
    let _ = run_approved("owo_room_share_terminal", watch_params)?;

    // List shared terminals reflects active grant.
    let listed = dispatcher.call_action("owo_room_list_shared_terminals", Map::new(), &human)?;
    assert_eq!(
        listed.get("grants").and_then(Value::as_array).map(Vec::len),
        Some(1)
    );

    // Elevate to Drive mode -> error
    let mut drive_params = Map::new();
    drive_params.insert("pane_id".to_owned(), json!("42"));
    drive_params.insert("peer_id".to_owned(), json!("peer-1"));
    drive_params.insert("mode".to_owned(), json!("drive"));
    let _ = run_approved("owo_room_share_terminal", drive_params)?;

    // Revoke terminal share -> running & grant cleared
    let mut revoke_params = Map::new();
    revoke_params.insert("pane_id".to_owned(), json!("42"));
    let _ = dispatcher.call_action("owo_room_revoke_terminal_share", revoke_params, &human)?;
    assert!(grants.active_grants(Instant::now()).is_empty());

    // Re-share Drive then kick_peer -> Mux status must drop from error back to running
    // and list_shared_terminals must prune the grant-backed pane.
    let mut drive2_params = Map::new();
    drive2_params.insert("pane_id".to_owned(), json!("42"));
    drive2_params.insert("peer_id".to_owned(), json!("peer-2"));
    drive2_params.insert("mode".to_owned(), json!("drive"));
    let _ = run_approved("owo_room_share_terminal", drive2_params)?;

    let mut kick_params = Map::new();
    kick_params.insert("peer_id".to_owned(), json!("peer-2"));
    let _ = dispatcher.call_action("owo_room_kick_peer", kick_params, &human)?;
    let listed_after_kick =
        dispatcher.call_action("owo_room_list_shared_terminals", Map::new(), &human)?;
    assert_eq!(
        listed_after_kick
            .get("terminals")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        listed_after_kick
            .get("grants")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );

    let statuses = received_statuses.lock().await.clone();
    assert_eq!(
        statuses,
        vec![
            "running",
            "needs_attention",
            "error",
            "running",
            "error",
            "running"
        ]
    );

    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn ttl_expiry_and_kick_peer_immediately_close_streams_without_client_frame() -> TestResult {
    let dir = unique_dir("expire-kick")?;
    let mux_sock = dir.join("mux.sock");
    let pty = Arc::new(LivePtyPair::open(80, 24)?);
    let (_mux, mux_task) = spawn_mock_mux_server(&mux_sock, pty).await?;

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let dispatcher = ControlRpcDispatcher::new(
        SessionGuard::new(),
        AdmitApprovalStore::new(),
        RoomPolicy::standard_loaded(),
    )
    .with_pty_grants(Arc::clone(&grants))
    .with_kill_switch(Arc::clone(&ks));

    let (addr, server_task) =
        spawn_bridge_server(Arc::clone(&grants), Arc::clone(&ks), None, mux_sock).await?;

    // 1. Short-TTL grant closes automatically without any client frame.
    let sid1 = NonZeroU64::new(11).ok_or("non-zero")?;
    let _ = grants.issue_grant(
        PtyGrantRequest {
            peer_id: "peer-short".to_owned(),
            mux_session_id: sid1,
            mode: PtyMode::Watch,
            ttl: Duration::from_millis(120),
            approval_id: ApprovalId::parse("apr_40000000000000000000000000000001")?,
            peer_label: None,
        },
        Instant::now(),
    )?;
    let mut ws1 = connect_pty_ws(addr, 11, "peer-short").await?;
    let _ = ws1.next().await; // initial resize
    let close1 = tokio::time::timeout(Duration::from_millis(600), ws1.next())
        .await?
        .ok_or("expected expiry close")??;
    assert!(matches!(close1, ClientWsMsg::Close(_)));

    // 2. kick_peer immediately closes active stream without any client frame.
    let sid2 = NonZeroU64::new(12).ok_or("non-zero")?;
    let _ = grants.issue_grant(
        PtyGrantRequest {
            peer_id: "peer-kicked".to_owned(),
            mux_session_id: sid2,
            mode: PtyMode::Watch,
            ttl: Duration::from_secs(300),
            approval_id: ApprovalId::parse("apr_40000000000000000000000000000002")?,
            peer_label: None,
        },
        Instant::now(),
    )?;
    let mut ws2 = connect_pty_ws(addr, 12, "peer-kicked").await?;
    let _ = ws2.next().await; // initial resize

    let human = CallerContext::direct("host-human", ClaimedActor::Human);
    let mut kick_params = Map::new();
    kick_params.insert("peer_id".to_owned(), json!("peer-kicked"));
    let started = Instant::now();
    let _ = dispatcher.call_action("owo_room_kick_peer", kick_params, &human)?;

    let close2 = tokio::time::timeout(Duration::from_millis(200), ws2.next())
        .await?
        .ok_or("expected kick close")??;
    assert!(matches!(close2, ClientWsMsg::Close(_)));
    assert!(
        started.elapsed() <= Duration::from_millis(100),
        "kick_peer stream close took {:?}",
        started.elapsed()
    );

    server_task.abort();
    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn kill_switch_severs_5_concurrent_streams_and_revokes_all_grants_within_50ms() -> TestResult
{
    let dir = unique_dir("ks5")?;
    let mux_sock = dir.join("mux.sock");
    let audit_path = dir.join(PTY_AUDIT_FILENAME);
    let pty = Arc::new(LivePtyPair::open(80, 24)?);
    let (_mux, mux_task) = spawn_mock_mux_server(&mux_sock, pty).await?;

    let grants = Arc::new(PtyGrantStore::new());
    let ks = Arc::new(KillSwitch::new());
    let audit = Arc::new(PtyAuditLogger::open_at(&audit_path)?);
    let (addr, server_task) = spawn_bridge_server(
        Arc::clone(&grants),
        Arc::clone(&ks),
        Some(Arc::clone(&audit)),
        mux_sock,
    )
    .await?;

    let mut clients = Vec::new();
    for i in 1..=5_u64 {
        let sid = NonZeroU64::new(100 + i).ok_or("non-zero")?;
        let apr = ApprovalId::parse(&format!("apr_5000000000000000000000000000000{i}"))?;
        let mode = if i % 2 == 0 {
            PtyMode::Drive
        } else {
            PtyMode::Watch
        };
        let _ = grants.issue_grant(
            PtyGrantRequest {
                peer_id: format!("peer-{i}"),
                mux_session_id: sid,
                mode,
                ttl: Duration::from_secs(300),
                approval_id: apr,
                peer_label: None,
            },
            Instant::now(),
        )?;
        let mut ws = connect_pty_ws(addr, 100 + i, &format!("peer-{i}")).await?;
        let _ = ws.next().await; // consume initial resize so stream is fully established
        clients.push(ws);
    }
    assert_eq!(ks.active_stream_count(), 5);

    let started = Instant::now();
    let report = ks
        .trigger_and_wait(&grants, Some(&audit), KILL_SWITCH_SLA)
        .await;

    for mut ws in clients {
        let msg = tokio::time::timeout(Duration::from_millis(50), ws.next()).await?;
        assert!(
            matches!(msg, Some(Ok(ClientWsMsg::Close(_))) | None),
            "expected close frame after kill-switch, got {msg:?}"
        );
    }
    let elapsed = started.elapsed();

    assert!(
        elapsed <= KILL_SWITCH_SLA,
        "kill-switch teardown exceeded 50 ms SLA: {elapsed:?}"
    );
    assert!(report.newly_triggered);
    assert_eq!(report.revoked_grant_count, 5);
    assert_eq!(report.severed_stream_count, 5);
    assert!(grants.active_grants(Instant::now()).is_empty());

    // Subsequent handshakes rejected fail-closed with uniform 403.
    let (status_after, body_after) = raw_http_ws_attempt(addr, 101, Some("peer-1")).await?;
    assert_eq!(status_after, 403);
    assert_eq!(body_after, UNIFORM_FORBIDDEN_BODY);

    // Audit log contains kill_switch_triggered record.
    let raw_audit = fs::read_to_string(&audit_path)?;
    assert!(raw_audit.contains("kill_switch_triggered"));

    server_task.abort();
    mux_task.abort();
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
