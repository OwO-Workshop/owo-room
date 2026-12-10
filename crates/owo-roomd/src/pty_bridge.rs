//! Authenticated `/ws/pty/{session_id}` WebSocket-to-`OwO Mux` PTY bridge (`[ROOM-12]`).
//!
//! Enforces:
//! - Uniform HTTP `403 Forbidden` on handshake for nonexistent sessions, ungranted sessions,
//!   expired grants, missing peer identity, or engaged kill-switch (zero existence oracle).
//! - Hardened `mux/control.sock` connection (`0600`, non-symlink socket, `getpeereid()` +
//!   `LOCAL_PEERTOKEN` peer verification) speaking `OwO-Workshop/owo-mux#644`'s
//!   `ctl/pty_stream_attach` NDJSON framing.
//! - Strict `Watch`-mode stdin dropping at the WebSocket receive boundary (`0` bytes ever
//!   reach `mux/control.sock` / PTY), auditing every violation and closing with WebSocket
//!   code `1008` (Policy Violation) on the 3rd violation.
//! - Rejection of client-initiated `upgrade_to_drive` frames on the WSS wire.
//! - Host-initiated `Watch -> Drive` elevation via atomic grant swap + in-band
//!   `ctl/pty_stream_attach` upgrade on `mux/control.sock` + WSS `grant_updated` frame.
//! - Host-owned resize policy: peer resize requests are rejected and never mutate host PTY
//!   geometry; authoritative initial `(cols, rows)` and host resize events propagate to peers.
//! - Immediate stream teardown on `KillSwitch`, grant revocation, `kick_peer`, or TTL expiry.

use std::fs;
use std::num::NonZeroU64;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{Path as AxumPath, State, WebSocketUpgrade};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::{SinkExt, StreamExt};
use owo_ctl::{LogContext, LogLevel, PeerAuthPolicy, set_nosigpipe, verify_peer_with_policy};
use owo_room_core::ALLOW_UNAPPROVED_REMOTE_INPUT;
use owo_room_core::approval::ApprovalId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream as TokioUnixStream;
use tokio::sync::broadcast;

use crate::kill_switch::{ActivePtyStreamGuard, KillSwitch};
use crate::logging::emit_room_log;
use crate::pty_audit::{PtyAuditEvent, PtyAuditLogger};
use crate::pty_grants::{GrantEvent, PtyGrant, PtyGrantStore, PtyMode};

/// Number of `watch`-mode stdin violations before the bridge closes the WebSocket with `1008`.
pub const MAX_WATCH_STDIN_VIOLATIONS: u32 = 3;

/// Maximum raw byte payload permitted in a single PTY stdin/output frame (`64 KiB`).
pub const MAX_PTY_FRAME_BYTES: usize = 64 * 1024;

/// Maximum NDJSON line length accepted from `mux/control.sock` (`128 KiB` for base64 overhead).
const MAX_MUX_LINE_BYTES: usize = 128 * 1024;

/// WebSocket close code for Policy Violation (`RFC 6455 §7.4.1`).
pub const WS_CLOSE_POLICY_VIOLATION: u16 = 1008;

/// WebSocket close code for Going Away (`RFC 6455 §7.4.1`).
pub const WS_CLOSE_GOING_AWAY: u16 = 1001;

/// HTTP header used by default to carry the authenticated peer identity on `/ws/pty/{session_id}`.
pub const PEER_ID_HEADER: &str = "x-owo-peer-id";

/// Uniform HTTP `403 Forbidden` JSON body (identical for unknown session vs. ungranted session).
pub const UNIFORM_FORBIDDEN_BODY: &str = r#"{"error":"forbidden"}"#;

/// Timeout waiting for the initial `(cols, rows)` resize frame from `mux/control.sock`.
const MUX_ATTACH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

static NEXT_ATTACH_RPC_ID: AtomicI64 = AtomicI64::new(1);

/// Pluggable peer authenticator extracting the verified `peer_id` for a `/ws/pty/{session_id}`
/// upgrade request. Returning `None` triggers the uniform `403 Forbidden` response.
pub type PeerAuthenticator = Arc<dyn Fn(&HeaderMap) -> Option<String> + Send + Sync>;

/// Default peer authenticator reading the `X-OwO-Peer-Id` header (trimmed, non-empty).
#[must_use]
pub fn default_header_peer_authenticator() -> PeerAuthenticator {
    Arc::new(|headers: &HeaderMap| {
        headers
            .get(PEER_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned)
    })
}

/// Configuration & shared state for the `/ws/pty/{session_id}` bridge router.
#[derive(Clone)]
pub struct PtyBridgeState {
    pub grants: Arc<PtyGrantStore>,
    pub kill_switch: Arc<KillSwitch>,
    pub audit: Option<Arc<PtyAuditLogger>>,
    pub mux_socket_path: PathBuf,
    pub mux_peer_policy: PeerAuthPolicy,
    pub peer_auth: PeerAuthenticator,
}

impl PtyBridgeState {
    /// Creates a new [`PtyBridgeState`] with default header peer authentication and default
    /// fail-closed `mux/control.sock` peer verification.
    #[must_use]
    pub fn new(
        grants: Arc<PtyGrantStore>,
        kill_switch: Arc<KillSwitch>,
        audit: Option<Arc<PtyAuditLogger>>,
        mux_socket_path: PathBuf,
    ) -> Self {
        const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
        Self {
            grants,
            kill_switch,
            audit,
            mux_socket_path,
            mux_peer_policy: PeerAuthPolicy::default(),
            peer_auth: default_header_peer_authenticator(),
        }
    }

    /// Overrides the `mux/control.sock` kernel peer authentication policy (e.g. for local tests).
    #[must_use]
    pub fn with_mux_peer_policy(mut self, policy: PeerAuthPolicy) -> Self {
        self.mux_peer_policy = policy;
        self
    }

    /// Overrides the peer identity extractor for `/ws/pty/{session_id}` handshakes.
    #[must_use]
    pub fn with_peer_authenticator(mut self, auth: PeerAuthenticator) -> Self {
        self.peer_auth = auth;
        self
    }
}

/// Builds an `axum::Router` serving `/ws/pty/{session_id}` backed by `state`.
///
/// Can be mounted directly into `owo-room-server` or served standalone over loopback.
pub fn build_pty_router(state: PtyBridgeState) -> Router {
    Router::new()
        .route("/ws/pty/{session_id}", get(pty_ws_upgrade_handler))
        .with_state(state)
}

/// Errors connecting to or speaking `ctl/pty_stream_attach` on `mux/control.sock`.
#[derive(Debug, Error)]
pub enum PtyBridgeError {
    /// `mux/control.sock` failed symlink, socket type, permission, or peer-auth validation.
    #[error("mux control socket security check failed: {0}")]
    MuxSecurity(String),

    /// Underlying I/O error communicating with `mux/control.sock`.
    #[error("mux control socket I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// `owo-mux` rejected the `ctl/pty_stream_attach` handshake or returned a malformed frame.
    #[error("mux pty_stream_attach protocol error: {0}")]
    Protocol(String),
}

/// Server -> Browser WebSocket frames on `/ws/pty/{session_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerPtyFrame {
    /// Base64-encoded PTY output bytes from `OwO Mux`.
    Output { data: String },
    /// Authoritative host terminal dimensions from `OwO Mux`.
    Resize { cols: u16, rows: u16 },
    /// Host-initiated grant update (e.g. `Watch -> Drive` elevation with refreshed expiry).
    GrantUpdated {
        mode: PtyMode,
        expires_at_unix_ms: u64,
    },
    /// Non-fatal or policy error frame sent to the browser.
    Error { code: String, message: String },
}

/// Browser -> Server WebSocket frames on `/ws/pty/{session_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientPtyFrame {
    Stdin { data: String },
    Resize { cols: u16, rows: u16 },
    UpgradeToDrive {},
}

/// Builds the exact `OwO-Workshop/owo-mux#644` `ctl/pty_stream_attach` JSON-RPC NDJSON line.
#[must_use]
pub fn encode_mux_pty_stream_attach(
    id: i64,
    session_id: NonZeroU64,
    mode: PtyMode,
    approval_id: ApprovalId,
    peer_label: Option<&str>,
) -> String {
    let mut params = serde_json::Map::new();
    params.insert("session_id".to_owned(), json!(session_id.get()));
    params.insert("mode".to_owned(), json!(mode.as_str()));
    params.insert("approval_id".to_owned(), json!(approval_id.to_string()));
    if let Some(label) = peer_label {
        params.insert("peer_label".to_owned(), json!(label));
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "ctl/pty_stream_attach",
        "params": params,
    })
    .to_string()
}

fn uniform_forbidden_response() -> Response {
    let mut resp = (StatusCode::FORBIDDEN, UNIFORM_FORBIDDEN_BODY).into_response();
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn pty_ws_upgrade_handler(
    State(state): State<PtyBridgeState>,
    AxumPath(session_id_raw): AxumPath<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Fail-closed: kill-switch active -> uniform 403.
    if state.kill_switch.is_triggered() {
        emit_pty_reject("kill_switch");
        return uniform_forbidden_response();
    }

    // Parse NonZeroU64 session_id -> invalid or 0 returns uniform 403.
    let Ok(parsed_u64) = session_id_raw.parse::<u64>() else {
        emit_pty_reject("invalid_session_id");
        return uniform_forbidden_response();
    };
    let Some(session_id) = NonZeroU64::new(parsed_u64) else {
        emit_pty_reject("invalid_session_id");
        return uniform_forbidden_response();
    };

    // Authenticate peer identity -> missing/invalid returns uniform 403.
    let Some(peer_id) = (state.peer_auth)(&headers) else {
        emit_pty_reject("unauthenticated");
        return uniform_forbidden_response();
    };

    // Zero-trust grant lookup BEFORE touching mux/control.sock (zero existence oracle).
    let Some((grant, grant_rx)) =
        state
            .grants
            .lookup_and_subscribe(&peer_id, session_id, Instant::now())
    else {
        emit_pty_reject("no_active_grant");
        return uniform_forbidden_response();
    };

    // Register stream with kill-switch atomically before upgrade.
    let Ok(stream_guard) = state.kill_switch.register_stream() else {
        emit_pty_reject("kill_switch");
        return uniform_forbidden_response();
    };

    ws.max_message_size(MAX_MUX_LINE_BYTES)
        .max_frame_size(MAX_MUX_LINE_BYTES)
        .on_upgrade(move |socket| async move {
            run_pty_bridge_session(socket, state, grant, grant_rx, stream_guard).await;
        })
}

async fn run_pty_bridge_session(
    socket: WebSocket,
    state: PtyBridgeState,
    mut current_grant: PtyGrant,
    mut grant_rx: broadcast::Receiver<GrantEvent>,
    mut stream_guard: ActivePtyStreamGuard,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // Race pre-loop mux connect + attach + initial resize against KillSwitch so teardown
    // always stays within the <= 50 ms SLA even during handshake.
    if stream_guard.is_cancelled() {
        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
        return;
    }

    let mux_path = state.mux_socket_path.clone();
    let mux_policy = state.mux_peer_policy.clone();
    let connect_fut = tokio::task::spawn_blocking(move || {
        connect_verified_mux_socket_std(&mux_path, &mux_policy)
    });
    let std_stream = tokio::select! {
        biased;
        () = stream_guard.cancelled() => {
            let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
            return;
        }
        res = connect_fut => match res {
            Ok(Ok(s)) => s,
            _ => {
                let _ = send_server_frame(
                    &mut ws_tx,
                    &ServerPtyFrame::Error {
                        code: "mux_unavailable".to_owned(),
                        message: "terminal backend unavailable".to_owned(),
                    },
                )
                .await;
                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_unavailable").await;
                return;
            }
        }
    };

    let Ok(mux_stream) = TokioUnixStream::from_std(std_stream) else {
        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_unavailable").await;
        return;
    };

    if stream_guard.is_cancelled() {
        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
        return;
    }

    let (mux_read_half, mut mux_write_half) = mux_stream.into_split();
    let mut mux_reader = BufReader::new(mux_read_half);

    let attach_id = NEXT_ATTACH_RPC_ID.fetch_add(1, Ordering::Relaxed);
    let attach_line = encode_mux_pty_stream_attach(
        attach_id,
        current_grant.mux_session_id,
        current_grant.mode,
        current_grant.approval_id,
        current_grant.peer_label.as_deref(),
    );
    let write_ok = tokio::select! {
        biased;
        () = stream_guard.cancelled() => {
            let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
            return;
        }
        res = write_ndjson_line(&mut mux_write_half, &attach_line) => res.is_ok(),
    };
    if !write_ok {
        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_attach_write_failed").await;
        return;
    }

    // Consume initial authoritative (cols, rows) resize frame from owo-mux.
    let mut mux_line_buf = Vec::new();
    let initial_line = tokio::select! {
        biased;
        () = stream_guard.cancelled() => {
            let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
            return;
        }
        res = tokio::time::timeout(
            MUX_ATTACH_HANDSHAKE_TIMEOUT,
            read_bounded_async_line(&mut mux_reader, &mut mux_line_buf, MAX_MUX_LINE_BYTES),
        ) => match res {
            Ok(Ok(Some(line))) => line,
            _ => {
                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_attach_failed").await;
                return;
            }
        }
    };

    match parse_mux_downstream_frame(&initial_line) {
        Ok(frame @ ServerPtyFrame::Resize { .. }) => {
            if send_server_frame(&mut ws_tx, &frame).await.is_err() {
                return;
            }
        }
        _ => {
            let _ =
                send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, "mux_attach_rejected").await;
            return;
        }
    }

    record_audit(
        state.audit.as_deref(),
        &PtyAuditEvent::PtyConnected {
            peer_id: current_grant.peer_id.clone(),
            mux_session_id: current_grant.mux_session_id.get(),
            mode: current_grant.mode,
        },
    );
    emit_pty_lifecycle(
        LogLevel::Info,
        "pty.connected",
        &current_grant.peer_id,
        current_grant.mux_session_id.get(),
        Some(current_grant.mode.as_str()),
        None,
    );

    let mut watch_violations: u32 = 0;
    let disconnect_reason: String;

    loop {
        let expiry_deadline = tokio::time::Instant::from_std(current_grant.expires_at);
        let expiry_sleep = tokio::time::sleep_until(expiry_deadline);
        tokio::pin!(expiry_sleep);

        tokio::select! {
            biased;

            // 1. Global kill-switch: immediate teardown (<= 50 ms SLA).
            () = stream_guard.cancelled() => {
                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "kill_switch").await;
                disconnect_reason = "kill_switch".to_owned();
                break;
            }

            // 2. Grant TTL expiration: immediate close without waiting for next client frame.
            () = &mut expiry_sleep => {
                let _ = state.grants.sweep_expired(Instant::now());
                record_audit(
                    state.audit.as_deref(),
                    &PtyAuditEvent::GrantExpired {
                        peer_id: current_grant.peer_id.clone(),
                        mux_session_id: current_grant.mux_session_id.get(),
                    },
                );
                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, "grant_expired").await;
                disconnect_reason = "grant_expired".to_owned();
                break;
            }

            // 3. Real-time grant events (Watch -> Drive elevation, revoke_grant, kick_peer).
            ev = grant_rx.recv() => {
                match ev {
                    Ok(GrantEvent::Elevated {
                        mode,
                        approval_id,
                        expires_at,
                        expires_at_unix_ms,
                    }) => {
                        current_grant.mode = mode;
                        current_grant.approval_id = approval_id;
                        current_grant.expires_at = expires_at;
                        current_grant.expires_at_unix_ms = expires_at_unix_ms;

                        let upgrade_id = NEXT_ATTACH_RPC_ID.fetch_add(1, Ordering::Relaxed);
                        let upgrade_line = encode_mux_pty_stream_attach(
                            upgrade_id,
                            current_grant.mux_session_id,
                            current_grant.mode,
                            current_grant.approval_id,
                            current_grant.peer_label.as_deref(),
                        );
                        if write_ndjson_line(&mut mux_write_half, &upgrade_line).await.is_err() {
                            let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_upgrade_failed").await;
                            disconnect_reason = "mux_upgrade_failed".to_owned();
                            break;
                        }
                        if send_server_frame(
                            &mut ws_tx,
                            &ServerPtyFrame::GrantUpdated {
                                mode: current_grant.mode,
                                expires_at_unix_ms: current_grant.expires_at_unix_ms,
                            },
                        )
                        .await
                        .is_err()
                        {
                            disconnect_reason = "client_write_failed".to_owned();
                            break;
                        }
                        emit_pty_lifecycle(
                            LogLevel::Info,
                            "pty.grant_elevated",
                            &current_grant.peer_id,
                            current_grant.mux_session_id.get(),
                            Some(current_grant.mode.as_str()),
                            None,
                        );
                    }
                    Ok(GrantEvent::Revoked { reason }) => {
                        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, &reason).await;
                        disconnect_reason = reason;
                        break;
                    }
                    Ok(GrantEvent::Expired) => {
                        record_audit(
                            state.audit.as_deref(),
                            &PtyAuditEvent::GrantExpired {
                                peer_id: current_grant.peer_id.clone(),
                                mux_session_id: current_grant.mux_session_id.get(),
                            },
                        );
                        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, "grant_expired").await;
                        disconnect_reason = "grant_expired".to_owned();
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, "grant_revoked").await;
                        disconnect_reason = "grant_revoked".to_owned();
                        break;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Re-check authoritative grant state on lag and sync mux + peer if changed.
                        match state.grants.lookup_active(
                            &current_grant.peer_id,
                            current_grant.mux_session_id,
                            Instant::now(),
                        ) {
                            Some(fresh) => {
                                let changed = fresh.mode != current_grant.mode
                                    || fresh.approval_id != current_grant.approval_id
                                    || fresh.expires_at_unix_ms != current_grant.expires_at_unix_ms;
                                current_grant = fresh;
                                if changed {
                                    let upgrade_id =
                                        NEXT_ATTACH_RPC_ID.fetch_add(1, Ordering::Relaxed);
                                    let upgrade_line = encode_mux_pty_stream_attach(
                                        upgrade_id,
                                        current_grant.mux_session_id,
                                        current_grant.mode,
                                        current_grant.approval_id,
                                        current_grant.peer_label.as_deref(),
                                    );
                                    if write_ndjson_line(&mut mux_write_half, &upgrade_line)
                                        .await
                                        .is_err()
                                    {
                                        let _ = send_ws_close(
                                            &mut ws_tx,
                                            WS_CLOSE_GOING_AWAY,
                                            "mux_upgrade_failed",
                                        )
                                        .await;
                                        disconnect_reason = "mux_upgrade_failed".to_owned();
                                        break;
                                    }
                                    if send_server_frame(
                                        &mut ws_tx,
                                        &ServerPtyFrame::GrantUpdated {
                                            mode: current_grant.mode,
                                            expires_at_unix_ms: current_grant.expires_at_unix_ms,
                                        },
                                    )
                                    .await
                                    .is_err()
                                    {
                                        disconnect_reason = "client_write_failed".to_owned();
                                        break;
                                    }
                                }
                            }
                            None => {
                                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, "grant_revoked").await;
                                disconnect_reason = "grant_revoked".to_owned();
                                break;
                            }
                        }
                    }
                }
            }

            // 4. Downstream PTY output & host-owned resize events from OwO Mux.
            mux_line = read_bounded_async_line(&mut mux_reader, &mut mux_line_buf, MAX_MUX_LINE_BYTES) => {
                match mux_line {
                    Ok(Some(line)) => {
                        if let Ok(frame) = parse_mux_downstream_frame(&line)
                            && send_server_frame(&mut ws_tx, &frame).await.is_err()
                        {
                            disconnect_reason = "client_write_failed".to_owned();
                            break;
                        }
                    }
                    Ok(None) | Err(_) => {
                        let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_closed").await;
                        disconnect_reason = "mux_closed".to_owned();
                        break;
                    }
                }
            }

            // 5. Upstream WebSocket frames from remote peer.
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(msg @ (Message::Text(_) | Message::Binary(_)))) => {
                        let action = match msg {
                            Message::Text(text) => handle_client_text_frame(
                                text.as_str(),
                                &current_grant,
                                &mut watch_violations,
                                state.audit.as_deref(),
                            ),
                            Message::Binary(bytes) => handle_client_binary_stdin(
                                bytes.as_ref(),
                                &current_grant,
                                &mut watch_violations,
                                state.audit.as_deref(),
                            ),
                            _ => unreachable!(),
                        };
                        match action {
                            ClientFrameAction::ForwardStdinBase64 { encoded, byte_count } => {
                                let stdin_line = json!({
                                    "type": "stdin",
                                    "data": encoded,
                                })
                                .to_string();
                                if write_ndjson_line(&mut mux_write_half, &stdin_line).await.is_err() {
                                    let _ = send_ws_close(&mut ws_tx, WS_CLOSE_GOING_AWAY, "mux_write_failed").await;
                                    disconnect_reason = "mux_write_failed".to_owned();
                                    break;
                                }
                                record_audit(
                                    state.audit.as_deref(),
                                    &PtyAuditEvent::DriveStdinBytes {
                                        peer_id: current_grant.peer_id.clone(),
                                        mux_session_id: current_grant.mux_session_id.get(),
                                        byte_count,
                                    },
                                );
                            }
                            ClientFrameAction::SendError(err_frame) => {
                                if send_server_frame(&mut ws_tx, &err_frame).await.is_err() {
                                    disconnect_reason = "client_write_failed".to_owned();
                                    break;
                                }
                            }
                            ClientFrameAction::ClosePolicyViolation(reason) => {
                                let _ = send_ws_close(&mut ws_tx, WS_CLOSE_POLICY_VIOLATION, reason).await;
                                disconnect_reason = reason.to_owned();
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_tx.send(Message::Pong(payload)).await.is_err() {
                            disconnect_reason = "client_write_failed".to_owned();
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        disconnect_reason = "client_closed".to_owned();
                        break;
                    }
                    Some(Err(_)) => {
                        disconnect_reason = "client_error".to_owned();
                        break;
                    }
                }
            }
        }
    }

    emit_pty_lifecycle(
        LogLevel::Info,
        "pty.disconnected",
        &current_grant.peer_id,
        current_grant.mux_session_id.get(),
        Some(current_grant.mode.as_str()),
        Some(&disconnect_reason),
    );
    record_audit(
        state.audit.as_deref(),
        &PtyAuditEvent::PtyDisconnected {
            peer_id: current_grant.peer_id,
            mux_session_id: current_grant.mux_session_id.get(),
            reason: disconnect_reason,
        },
    );
}

fn emit_pty_reject(reason: &str) {
    let mut fields = Map::new();
    fields.insert("reason".to_owned(), Value::String(reason.to_owned()));
    emit_room_log(
        LogLevel::Warn,
        "room::pty_bridge",
        "pty.handshake_rejected",
        LogContext::default(),
        fields,
    );
}

fn emit_pty_lifecycle(
    level: LogLevel,
    event: &str,
    peer_id: &str,
    mux_session_id: u64,
    mode: Option<&str>,
    reason: Option<&str>,
) {
    let mut fields = Map::new();
    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_owned()));
    fields.insert(
        "mux_session_id".to_owned(),
        Value::Number(serde_json::Number::from(mux_session_id)),
    );
    if let Some(m) = mode {
        fields.insert("mode".to_owned(), Value::String(m.to_owned()));
    }
    if let Some(r) = reason {
        fields.insert("reason".to_owned(), Value::String(r.to_owned()));
    }
    emit_room_log(
        level,
        "room::pty_bridge",
        event,
        LogContext::default(),
        fields,
    );
}

enum ClientFrameAction {
    ForwardStdinBase64 { encoded: String, byte_count: usize },
    SendError(ServerPtyFrame),
    ClosePolicyViolation(&'static str),
}

fn handle_client_text_frame(
    text: &str,
    grant: &PtyGrant,
    watch_violations: &mut u32,
    audit: Option<&PtyAuditLogger>,
) -> ClientFrameAction {
    let parsed: Result<ClientPtyFrame, _> = serde_json::from_str(text);
    match parsed {
        Ok(ClientPtyFrame::Stdin { data }) => {
            let Ok(decoded) = BASE64_STANDARD.decode(data.as_bytes()) else {
                return ClientFrameAction::SendError(ServerPtyFrame::Error {
                    code: "invalid_frame".to_owned(),
                    message: "stdin data must be valid base64".to_owned(),
                });
            };
            if decoded.len() > MAX_PTY_FRAME_BYTES {
                return ClientFrameAction::SendError(ServerPtyFrame::Error {
                    code: "frame_too_large".to_owned(),
                    message: "stdin payload exceeds 64 KiB limit".to_owned(),
                });
            }
            enforce_stdin_policy(&data, decoded.len(), grant, watch_violations, audit)
        }
        Ok(ClientPtyFrame::UpgradeToDrive {}) => {
            ClientFrameAction::SendError(ServerPtyFrame::Error {
                code: "upgrade_forbidden".to_owned(),
                message: "client-initiated upgrade_to_drive is forbidden".to_owned(),
            })
        }
        Ok(ClientPtyFrame::Resize { .. }) => ClientFrameAction::SendError(ServerPtyFrame::Error {
            code: "resize_forbidden".to_owned(),
            message: "peer resize requests are rejected; host owns terminal dimensions".to_owned(),
        }),
        Err(_) => ClientFrameAction::SendError(ServerPtyFrame::Error {
            code: "invalid_frame".to_owned(),
            message: "unsupported or malformed client frame".to_owned(),
        }),
    }
}

fn handle_client_binary_stdin(
    bytes: &[u8],
    grant: &PtyGrant,
    watch_violations: &mut u32,
    audit: Option<&PtyAuditLogger>,
) -> ClientFrameAction {
    if bytes.len() > MAX_PTY_FRAME_BYTES {
        return ClientFrameAction::SendError(ServerPtyFrame::Error {
            code: "frame_too_large".to_owned(),
            message: "stdin payload exceeds 64 KiB limit".to_owned(),
        });
    }
    if grant.mode == PtyMode::Watch {
        return enforce_stdin_policy("", bytes.len(), grant, watch_violations, audit);
    }
    let encoded = BASE64_STANDARD.encode(bytes);
    enforce_stdin_policy(&encoded, bytes.len(), grant, watch_violations, audit)
}

fn enforce_stdin_policy(
    encoded_base64: &str,
    byte_count: usize,
    grant: &PtyGrant,
    watch_violations: &mut u32,
    audit: Option<&PtyAuditLogger>,
) -> ClientFrameAction {
    const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
    match grant.mode {
        PtyMode::Watch => {
            *watch_violations = watch_violations.saturating_add(1);
            record_audit(
                audit,
                &PtyAuditEvent::WatchStdinViolation {
                    peer_id: grant.peer_id.clone(),
                    mux_session_id: grant.mux_session_id.get(),
                    violation_count: *watch_violations,
                    dropped_bytes: byte_count,
                },
            );
            if *watch_violations >= MAX_WATCH_STDIN_VIOLATIONS {
                ClientFrameAction::ClosePolicyViolation("watch_stdin_policy_violation")
            } else {
                ClientFrameAction::SendError(ServerPtyFrame::Error {
                    code: "stdin_forbidden".to_owned(),
                    message: "stdin is dropped in watch mode".to_owned(),
                })
            }
        }
        PtyMode::Drive => {
            if grant.is_expired(Instant::now()) {
                return ClientFrameAction::ClosePolicyViolation("grant_expired");
            }
            ClientFrameAction::ForwardStdinBase64 {
                encoded: encoded_base64.to_owned(),
                byte_count,
            }
        }
    }
}

fn connect_verified_mux_socket_std(
    path: &Path,
    peer_policy: &PeerAuthPolicy,
) -> Result<StdUnixStream, PtyBridgeError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| PtyBridgeError::MuxSecurity(format!("stat failed: {err}")))?;
    if meta.file_type().is_symlink() {
        return Err(PtyBridgeError::MuxSecurity(
            "refusing to connect to symlinked mux/control.sock".to_owned(),
        ));
    }
    if !meta.file_type().is_socket() {
        return Err(PtyBridgeError::MuxSecurity(
            "mux/control.sock is not a Unix domain socket".to_owned(),
        ));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(PtyBridgeError::MuxSecurity(format!(
            "mux/control.sock has insecure mode {mode:#05o} (expected 0600)"
        )));
    }

    let std_stream = StdUnixStream::connect(path)?;
    set_nosigpipe(std_stream.as_raw_fd())
        .map_err(|err| PtyBridgeError::MuxSecurity(format!("SO_NOSIGPIPE failed: {err}")))?;
    verify_peer_with_policy(std_stream.as_raw_fd(), peer_policy)
        .map_err(|err| PtyBridgeError::MuxSecurity(format!("peer auth rejected: {err}")))?;
    std_stream.set_nonblocking(true)?;
    Ok(std_stream)
}

fn parse_mux_downstream_frame(line: &str) -> Result<ServerPtyFrame, PtyBridgeError> {
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|err| PtyBridgeError::Protocol(format!("invalid JSON from mux: {err}")))?;
    let Some(obj) = value.as_object() else {
        return Err(PtyBridgeError::Protocol(
            "mux frame must be a JSON object".to_owned(),
        ));
    };
    let Some(frame_type) = obj.get("type").and_then(Value::as_str) else {
        return Err(PtyBridgeError::Protocol(
            "mux frame missing string 'type'".to_owned(),
        ));
    };
    match frame_type {
        "output" => {
            let Some(data) = obj.get("data").and_then(Value::as_str) else {
                return Err(PtyBridgeError::Protocol(
                    "output frame missing string 'data'".to_owned(),
                ));
            };
            Ok(ServerPtyFrame::Output {
                data: data.to_owned(),
            })
        }
        "resize" => {
            let cols = obj
                .get("cols")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&v| v > 0)
                .ok_or_else(|| {
                    PtyBridgeError::Protocol("resize missing positive cols".to_owned())
                })?;
            let rows = obj
                .get("rows")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&v| v > 0)
                .ok_or_else(|| {
                    PtyBridgeError::Protocol("resize missing positive rows".to_owned())
                })?;
            Ok(ServerPtyFrame::Resize { cols, rows })
        }
        "error" => {
            let code = obj
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("mux_error")
                .to_owned();
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("mux reported an error")
                .to_owned();
            Ok(ServerPtyFrame::Error { code, message })
        }
        other => Err(PtyBridgeError::Protocol(format!(
            "unexpected mux frame type '{other}'"
        ))),
    }
}

async fn write_ndjson_line(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    line: &str,
) -> Result<(), std::io::Error> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn read_bounded_async_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<Option<String>, std::io::Error> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(nl_pos).saturating_add(1) > max_bytes {
                buf.clear();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "mux NDJSON line exceeded bound",
                ));
            }
            buf.extend_from_slice(&available[..=nl_pos]);
            reader.consume(nl_pos + 1);
            break;
        }
        if buf.len().saturating_add(available.len()) > max_bytes {
            buf.clear();
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "mux NDJSON line exceeded bound",
            ));
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    let raw = std::mem::take(buf);
    let text = String::from_utf8(raw).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "mux NDJSON line was not valid UTF-8",
        )
    })?;
    Ok(Some(text))
}

async fn send_server_frame(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    frame: &ServerPtyFrame,
) -> Result<(), axum::Error> {
    let Ok(payload) = serde_json::to_string(frame) else {
        return Ok(());
    };
    ws_tx.send(Message::Text(payload.into())).await
}

async fn send_ws_close(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: u16,
    reason: &str,
) -> Result<(), axum::Error> {
    let frame = CloseFrame {
        code,
        reason: reason.to_owned().into(),
    };
    let _ = ws_tx.send(Message::Close(Some(frame))).await;
    ws_tx.close().await
}

fn record_audit(audit: Option<&PtyAuditLogger>, event: &PtyAuditEvent) {
    if let Some(logger) = audit {
        logger.record_or_log(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_mux_attach_matches_owo_mux_644_wire_schema() -> Result<(), Box<dyn std::error::Error>>
    {
        let sid = NonZeroU64::new(9).ok_or("non-zero")?;
        let apr = ApprovalId::parse("apr_0123456789abcdef0123456789abcdef")?;
        let line = encode_mux_pty_stream_attach(7, sid, PtyMode::Watch, apr, Some("Bob"));
        let val: Value = serde_json::from_str(&line)?;
        assert_eq!(val["jsonrpc"], "2.0");
        assert_eq!(val["id"], 7);
        assert_eq!(val["method"], "ctl/pty_stream_attach");
        assert_eq!(val["params"]["session_id"], 9);
        assert_eq!(val["params"]["mode"], "watch");
        assert_eq!(
            val["params"]["approval_id"],
            "apr_0123456789abcdef0123456789abcdef"
        );
        assert_eq!(val["params"]["peer_label"], "Bob");
        Ok(())
    }

    #[test]
    fn client_upgrade_to_drive_and_resize_frames_are_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let grant = PtyGrant {
            peer_id: "peer-1".to_owned(),
            mux_session_id: NonZeroU64::new(1).ok_or("non-zero")?,
            mode: PtyMode::Watch,
            expires_at: Instant::now() + Duration::from_secs(60),
            expires_at_unix_ms: 0,
            approval_id: ApprovalId::parse("apr_abcdef0123456789abcdef0123456789")?,
            peer_label: None,
        };
        let mut violations = 0;

        let upg = handle_client_text_frame(
            r#"{"type":"upgrade_to_drive"}"#,
            &grant,
            &mut violations,
            None,
        );
        assert!(matches!(
            upg,
            ClientFrameAction::SendError(ServerPtyFrame::Error { code, .. })
                if code == "upgrade_forbidden"
        ));

        let rsz = handle_client_text_frame(
            r#"{"type":"resize","cols":120,"rows":40}"#,
            &grant,
            &mut violations,
            None,
        );
        assert!(matches!(
            rsz,
            ClientFrameAction::SendError(ServerPtyFrame::Error { code, .. })
                if code == "resize_forbidden"
        ));
        assert_eq!(violations, 0);
        Ok(())
    }
}
