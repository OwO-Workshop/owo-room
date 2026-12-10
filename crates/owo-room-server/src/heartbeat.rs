//! Server-initiated WebSocket heartbeat (`25s` Ping, `10s` Pong timeout) and `64 KiB`
//! maximum frame/message size enforcement (closing oversized peers with `1009`).

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};

/// Default server-initiated WebSocket `Ping` interval (`25s`).
pub const HEARTBEAT_PING_INTERVAL: Duration = Duration::from_secs(25);

/// Default maximum wait for a client `Pong` before disconnecting (`10s`).
pub const HEARTBEAT_PONG_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum permitted WebSocket frame and assembled message size (`64 KiB`).
pub const MAX_WS_MESSAGE_BYTES: usize = 65_536;

/// RFC 6455 close code: Going Away (sent on room teardown).
pub const WS_CLOSE_GOING_AWAY: u16 = 1001;

/// RFC 6455 close code: Message Too Big (sent when a frame/message exceeds `64 KiB`).
pub const WS_CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

/// Heartbeat and message-size configuration for WebSocket connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeartbeatConfig {
    /// Interval between server-initiated `Ping` frames (default `25s`).
    pub ping_interval: Duration,
    /// Deadline after sending a `Ping` to receive a `Pong` (default `10s`).
    pub pong_timeout: Duration,
    /// Maximum allowed frame/message payload size in bytes (default `65_536`).
    pub max_message_bytes: usize,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            ping_interval: HEARTBEAT_PING_INTERVAL,
            pong_timeout: HEARTBEAT_PONG_TIMEOUT,
            max_message_bytes: MAX_WS_MESSAGE_BYTES,
        }
    }
}

/// Outcome returned when a WebSocket heartbeat loop terminates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsCloseReason {
    /// Room shutdown requested; Close `1001` sent to peer.
    Shutdown,
    /// Peer failed to answer a `Ping` with `Pong` before `pong_timeout`.
    PongTimeout,
    /// Peer sent a frame/message exceeding `max_message_bytes`; Close `1009` sent.
    MessageTooBig,
    /// Peer initiated a clean close.
    PeerClosed,
    /// Underlying socket/protocol error.
    TransportError,
}

/// Returns the byte length of a WebSocket message payload.
#[must_use]
pub fn message_payload_len(msg: &Message) -> usize {
    match msg {
        Message::Text(s) => s.len(),
        Message::Binary(b) | Message::Ping(b) | Message::Pong(b) => b.len(),
        Message::Close(Some(frame)) => frame.reason.len(),
        Message::Close(None) => 0,
    }
}

/// Runs the server-side WebSocket heartbeat and frame-size enforcement loop until
/// shutdown, peer close, `Pong` timeout, or oversized frame (`> 64 KiB`).
pub async fn run_heartbeat_loop(
    mut socket: WebSocket,
    cfg: HeartbeatConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) -> WsCloseReason {
    if *shutdown_rx.borrow() {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: WS_CLOSE_GOING_AWAY,
                reason: "room closing".into(),
            })))
            .await;
        return WsCloseReason::Shutdown;
    }

    let ping_interval = cfg.ping_interval.max(Duration::from_millis(1));
    let pong_timeout = cfg.pong_timeout.max(Duration::from_millis(1));
    let mut ping_ticker = tokio::time::interval(ping_interval);
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Skip the immediate zero-delay tick so the first Ping fires after `ping_interval`.
    ping_ticker.tick().await;

    let mut awaiting_pong = false;
    let pong_sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(pong_sleep);

    loop {
        tokio::select! {
            biased;

            () = async { let _ = shutdown_rx.wait_for(|&stopped| stopped).await; } => {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: WS_CLOSE_GOING_AWAY,
                        reason: "room closing".into(),
                    })))
                    .await;
                return WsCloseReason::Shutdown;
            }

            () = &mut pong_sleep, if awaiting_pong => {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: WS_CLOSE_GOING_AWAY,
                        reason: "heartbeat timeout".into(),
                    })))
                    .await;
                return WsCloseReason::PongTimeout;
            }

            _ = ping_ticker.tick(), if !awaiting_pong => {
                if socket.send(Message::Ping(b"owo-ping".to_vec().into())).await.is_err() {
                    return WsCloseReason::TransportError;
                }
                awaiting_pong = true;
                pong_sleep.as_mut().reset(Instant::now() + pong_timeout);
            }

            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(msg)) => {
                        if message_payload_len(&msg) > cfg.max_message_bytes {
                            let _ = socket
                                .send(Message::Close(Some(CloseFrame {
                                    code: WS_CLOSE_MESSAGE_TOO_BIG,
                                    reason: "message exceeds 64 KiB limit".into(),
                                })))
                                .await;
                            return WsCloseReason::MessageTooBig;
                        }
                        match msg {
                            Message::Pong(_) => {
                                awaiting_pong = false;
                            }
                            Message::Ping(payload) => {
                                if socket.send(Message::Pong(payload)).await.is_err() {
                                    return WsCloseReason::TransportError;
                                }
                            }
                            Message::Close(_) => {
                                return WsCloseReason::PeerClosed;
                            }
                            Message::Text(_) | Message::Binary(_) => {}
                        }
                    }
                    Some(Err(err)) => {
                        if err.to_string().contains("too long") {
                            let _ = socket
                                .send(Message::Close(Some(CloseFrame {
                                    code: WS_CLOSE_MESSAGE_TOO_BIG,
                                    reason: "message exceeds 64 KiB limit".into(),
                                })))
                                .await;
                            return WsCloseReason::MessageTooBig;
                        }
                        return WsCloseReason::TransportError;
                    }
                    None => {
                        return WsCloseReason::PeerClosed;
                    }
                }
            }
        }
    }
}
