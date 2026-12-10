//! Zero-idle-port ephemeral guest HTTP/WSS server, per-IP/global rate limiting, and
//! WebSocket heartbeat/frame-size enforcement for OwO Room.

pub mod heartbeat;
pub mod listener;
pub mod rate_limit;
pub mod signaling;
