//! Knocking-room lobby, Pillar 5 `admit_peer` Micro-Approval Card gate, 2–5 peer WebRTC
//! mesh signaling relay, and instant `kick_peer` revocation.
//!
//! Enforces:
//! - `#[serde(deny_unknown_fields)]` on all client-to-server signaling messages.
//! - Constant-time `capability_token` check on `Knock` before lobby/card allocation.
//! - Direct `HostJoin` via ephemeral `HostSeatToken` without knocking or staging a card.
//! - Zero pre-admission metadata leakage in `LobbyWaiting`.
//! - Server-stamped `from` on `SignalOffer` / `SignalAnswer` / `SignalIce` strictly between
//!   `Admitted` peers.
//! - Dedicated non-droppable out-of-band close channel for immediate `4003` denial and
//!   `4008` `kick_peer` revocation (cannot be starved by a full data queue).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use owo_ctl::{LogContext, LogLevel, OwoLogger};
use owo_room_core::approval::{
    ACTION_ADMIT_PEER, AdmitApprovalStore, AdmitPeerPayload, ApprovalCard, ApprovalCardState,
    ApprovalError, ApprovalId,
};
use owo_room_core::config::TurnConfig;
use owo_room_core::peer::{
    DisplayName, HostSeatToken, MAX_PEERS, PeerError, PeerId, PeerRole, PeerState, SessionToken,
    check_admitted_capacity, check_lobby_capacity, validate_peer_transition,
};
use owo_room_core::token::{CapabilityToken, REDACTED, RoomId};
pub use owo_room_core::turn::IceServer;
use owo_room_core::{REQUIRE_KNOCKING_ROOM, REQUIRE_VISIBLE_REC_INDICATOR};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant as TokioInstant, MissedTickBehavior};
use zeroize::Zeroize;

use crate::heartbeat::{
    HeartbeatConfig, WS_CLOSE_GOING_AWAY, WS_CLOSE_MESSAGE_TOO_BIG, WsCloseReason,
    message_payload_len,
};

/// Default public STUN servers used when `[turn]` is absent or disabled in `room.toml`.
pub const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

/// Application WebSocket close code: unauthorized (`capability_token`, `host_seat_token`, or unknown session).
pub const WS_CLOSE_UNAUTHORIZED: u16 = 4001;

/// Application WebSocket close code: host denied admission or knock TTL expired.
pub const WS_CLOSE_ADMISSION_DENIED: u16 = 4003;

/// Application WebSocket close code: peer evicted via `kick_peer` or revoked `session_token`.
pub const WS_CLOSE_KICKED: u16 = 4008;

/// Application WebSocket close code: lobby waiter cap (`16`) or room peer cap (`5`) reached.
pub const WS_CLOSE_CAPACITY: u16 = 4009;

/// Bounded per-peer outbound JSON signaling queue depth.
const OUTBOUND_QUEUE_CAPACITY: usize = 64;

static SIGNALING_LOG_IO_WARNED: AtomicBool = AtomicBool::new(false);

fn emit_signaling_log(
    logger: Option<&OwoLogger>,
    level: LogLevel,
    room_id: Option<RoomId>,
    event: &str,
    build_fields: impl FnOnce() -> Map<String, Value>,
) {
    let sink: &OwoLogger = match logger {
        Some(l) => l,
        None => match OwoLogger::global() {
            Some(g) => g,
            None => return,
        },
    };
    if !sink.is_enabled(level) {
        return;
    }
    let session_str = room_id.map(|id| id.to_string());
    let ctx = LogContext {
        session_id: session_str.as_deref(),
        request_id: None,
    };
    if let Err(err) = sink.emit(level, "room::signaling", event, ctx, build_fields())
        && !SIGNALING_LOG_IO_WARNED.swap(true, Ordering::Relaxed)
    {
        eprintln!("owo-room-server: structured log sink unavailable (continuing): {err}");
    }
}

/// Typed fail-closed errors for signaling operations and host admission controls.
#[derive(Debug, Error)]
pub enum SignalingError {
    /// Peer domain or capacity error (`RoomFull`, `LobbyFull`, invalid transition, etc.).
    #[error(transparent)]
    Peer(#[from] PeerError),

    /// Pillar 5 approval store error (not found, already consumed, expired, BLAKE3 mismatch).
    #[error(transparent)]
    Approval(#[from] ApprovalError),

    /// Target peer was not found in the active room or lobby.
    #[error("peer not found: {0}")]
    PeerNotFound(PeerId),

    /// Internal hub lock was poisoned.
    #[error("signaling hub state lock poisoned")]
    LockPoisoned,
}

/// Resolves the `ice_servers` list for admitted peers.
///
/// Uses configured BYO `[turn]` URLs when `turn` is present and enabled; otherwise falls
/// back to `default_stun_servers` (or [`DEFAULT_STUN_SERVERS`] when empty).
#[must_use]
pub fn resolve_ice_servers(
    turn: Option<&TurnConfig>,
    default_stun_servers: &[String],
) -> Vec<IceServer> {
    if let Some(cfg) = turn
        && cfg.enabled
        && !cfg.urls.is_empty()
    {
        return vec![IceServer {
            urls: cfg.urls.clone(),
            username: cfg.username.clone(),
            credential: None,
        }];
    }
    let stun_urls: Vec<String> = if default_stun_servers.is_empty() {
        DEFAULT_STUN_SERVERS.iter().map(|&s| s.to_owned()).collect()
    } else {
        default_stun_servers.to_vec()
    };
    vec![IceServer {
        urls: stun_urls,
        username: None,
        credential: None,
    }]
}

/// Strict client-to-server WebSocket signaling messages.
///
/// Rejects any unknown or spoofed fields (such as client-supplied `from`) via
/// `#[serde(deny_unknown_fields)]`. Redacts secret tokens in `Debug` and zeroizes them on drop.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    /// Direct host-seat authentication for the local Host Browser Tab.
    HostJoin {
        host_seat_token: String,
        display_name: String,
    },
    /// Remote guest knocking request requiring valid 256-bit `capability_token`.
    Knock {
        capability_token: String,
        display_name: String,
    },
    /// WebRTC SDP offer routed to `to` (server stamps `from`).
    SignalOffer { to: String, sdp: String },
    /// WebRTC SDP answer routed to `to` (server stamps `from`).
    SignalAnswer { to: String, sdp: String },
    /// WebRTC ICE candidate routed to `to` (server stamps `from`).
    SignalIce {
        to: String,
        candidate: String,
        #[serde(default)]
        sdp_mid: Option<String>,
        #[serde(default)]
        sdp_m_line_index: Option<u16>,
    },
    /// Explicit session resume check (rejects revoked or unknown `session_token` fail-closed).
    Resume { session_token: String },
}

impl fmt::Debug for ClientMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostJoin { display_name, .. } => f
                .debug_struct("HostJoin")
                .field("host_seat_token", &REDACTED)
                .field("display_name", display_name)
                .finish(),
            Self::Knock { display_name, .. } => f
                .debug_struct("Knock")
                .field("capability_token", &REDACTED)
                .field("display_name", display_name)
                .finish(),
            Self::SignalOffer { to, sdp } => f
                .debug_struct("SignalOffer")
                .field("to", to)
                .field("sdp_len", &sdp.len())
                .finish(),
            Self::SignalAnswer { to, sdp } => f
                .debug_struct("SignalAnswer")
                .field("to", to)
                .field("sdp_len", &sdp.len())
                .finish(),
            Self::SignalIce {
                to,
                sdp_mid,
                sdp_m_line_index,
                ..
            } => f
                .debug_struct("SignalIce")
                .field("to", to)
                .field("sdp_mid", sdp_mid)
                .field("sdp_m_line_index", sdp_m_line_index)
                .finish(),
            Self::Resume { .. } => f
                .debug_struct("Resume")
                .field("session_token", &REDACTED)
                .finish(),
        }
    }
}

impl Drop for ClientMessage {
    fn drop(&mut self) {
        match self {
            Self::HostJoin {
                host_seat_token, ..
            } => host_seat_token.zeroize(),
            Self::Knock {
                capability_token, ..
            } => capability_token.zeroize(),
            Self::Resume { session_token } => session_token.zeroize(),
            Self::SignalOffer { .. } | Self::SignalAnswer { .. } | Self::SignalIce { .. } => {}
        }
    }
}

/// Public peer summary visible only to [`PeerState::Admitted`] peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub peer_id: PeerId,
    pub display_name: String,
    pub role: PeerRole,
}

/// Reason included in [`ServerMessage::PeerLeft`] broadcasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerLeaveReason {
    Disconnected,
    Kicked,
}

/// Server-to-client WebSocket signaling messages.
///
/// Redacts `session_token` in `Debug` and zeroizes it on drop.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Pre-admission lobby acknowledgement containing ZERO peer, SDP, or ICE metadata.
    LobbyWaiting {
        peer_id: PeerId,
        approval_id: ApprovalId,
    },
    /// Delivered strictly upon explicit Pillar 5 host approval (or direct `HostJoin`).
    Admitted {
        peer_id: PeerId,
        session_token: String,
        ice_servers: Vec<IceServer>,
        peers: Vec<PeerSummary>,
    },
    /// Broadcast to existing `Admitted` peers when a new peer joins.
    PeerJoined { peer: PeerSummary },
    /// Broadcast to remaining `Admitted` peers when a peer leaves or is kicked.
    PeerLeft {
        peer_id: PeerId,
        reason: PeerLeaveReason,
    },
    /// Relayed WebRTC SDP offer with server-stamped `from`.
    SignalOffer { from: PeerId, sdp: String },
    /// Relayed WebRTC SDP answer with server-stamped `from`.
    SignalAnswer { from: PeerId, sdp: String },
    /// Relayed WebRTC ICE candidate with server-stamped `from`.
    SignalIce {
        from: PeerId,
        candidate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_m_line_index: Option<u16>,
    },
    /// Mandatory visible `OwO Speak` recording transparency broadcast (`REQUIRE_VISIBLE_REC_INDICATOR`).
    ///
    /// Serializes strictly `{"type":"recording_status","recording":<bool>}` — zero transcripts,
    /// speaker names, PII, or `record_id`.
    RecordingStatus { recording: bool },
    /// Typed signaling error frame.
    Error { code: String, message: String },
}

impl fmt::Debug for ServerMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LobbyWaiting {
                peer_id,
                approval_id,
            } => f
                .debug_struct("LobbyWaiting")
                .field("peer_id", peer_id)
                .field("approval_id", approval_id)
                .finish(),
            Self::Admitted {
                peer_id,
                ice_servers,
                peers,
                ..
            } => f
                .debug_struct("Admitted")
                .field("peer_id", peer_id)
                .field("session_token", &REDACTED)
                .field("ice_servers", ice_servers)
                .field("peers", peers)
                .finish(),
            Self::PeerJoined { peer } => f.debug_struct("PeerJoined").field("peer", peer).finish(),
            Self::PeerLeft { peer_id, reason } => f
                .debug_struct("PeerLeft")
                .field("peer_id", peer_id)
                .field("reason", reason)
                .finish(),
            Self::SignalOffer { from, sdp } => f
                .debug_struct("SignalOffer")
                .field("from", from)
                .field("sdp_len", &sdp.len())
                .finish(),
            Self::SignalAnswer { from, sdp } => f
                .debug_struct("SignalAnswer")
                .field("from", from)
                .field("sdp_len", &sdp.len())
                .finish(),
            Self::SignalIce {
                from,
                sdp_mid,
                sdp_m_line_index,
                ..
            } => f
                .debug_struct("SignalIce")
                .field("from", from)
                .field("sdp_mid", sdp_mid)
                .field("sdp_m_line_index", sdp_m_line_index)
                .finish(),
            Self::RecordingStatus { recording } => f
                .debug_struct("RecordingStatus")
                .field("recording", recording)
                .finish(),
            Self::Error { code, message } => f
                .debug_struct("Error")
                .field("code", code)
                .field("message", message)
                .finish(),
        }
    }
}

impl Drop for ServerMessage {
    fn drop(&mut self) {
        if let Self::Admitted { session_token, .. } = self {
            session_token.zeroize();
        }
    }
}

/// Snapshot of a pending knock for `owo_room_list_knocks` and `owo ui room`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingKnockInfo {
    pub peer_id: PeerId,
    pub approval_id: ApprovalId,
    pub display_name: String,
    pub client_ip: IpAddr,
}

/// Out-of-band WebSocket close signal `(close_code, reason)`.
pub type CloseSignal = Option<(u16, &'static str)>;

/// Dedicated per-peer outbound signaling and non-droppable out-of-band close handle.
///
/// Close signals (`4001`, `4003`, `4008`, `4009`) travel over `close_tx` (`watch`), so a
/// flooded data queue can never drop or delay a `kick_peer` or `deny_peer` termination.
#[derive(Clone)]
pub struct PeerSink {
    data_tx: mpsc::Sender<ServerMessage>,
    close_tx: watch::Sender<CloseSignal>,
}

impl PeerSink {
    /// Creates a matched `(PeerSink, data_rx, close_rx)` triple for a peer connection.
    #[must_use]
    pub fn channel() -> (
        Self,
        mpsc::Receiver<ServerMessage>,
        watch::Receiver<CloseSignal>,
    ) {
        let (data_tx, data_rx) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
        let (close_tx, close_rx) = watch::channel(None);
        (Self { data_tx, close_tx }, data_rx, close_rx)
    }

    /// Non-blocking JSON send (bounded by [`OUTBOUND_QUEUE_CAPACITY`]).
    ///
    /// On outbound queue saturation, logs a structured warning and closes the slow consumer
    /// fail-closed rather than silently dropping signaling frames.
    pub fn send(&self, msg: ServerMessage) {
        if let Err(err) = self.data_tx.try_send(msg) {
            match err {
                mpsc::error::TrySendError::Full(_) => {
                    emit_signaling_log(
                        None,
                        LogLevel::Warn,
                        None,
                        "signaling.outbound_queue_full",
                        Map::new,
                    );
                    self.close(4008, "outbound_queue_full");
                }
                mpsc::error::TrySendError::Closed(_) => {}
            }
        }
    }

    /// Infallible out-of-band WebSocket Close signal (cannot be dropped by a full data queue).
    pub fn close(&self, code: u16, reason: &'static str) {
        self.close_tx.send_replace(Some((code, reason)));
    }
}

struct LobbyEntry {
    peer_id: PeerId,
    display_name: DisplayName,
    client_ip: IpAddr,
    approval_id: ApprovalId,
    sink: PeerSink,
}

struct AdmittedEntry {
    peer_id: PeerId,
    display_name: DisplayName,
    role: PeerRole,
    session_token: SessionToken,
    sink: PeerSink,
}

impl AdmittedEntry {
    fn summary(&self) -> PeerSummary {
        PeerSummary {
            peer_id: self.peer_id,
            display_name: self.display_name.as_str().to_owned(),
            role: self.role,
        }
    }
}

struct HubState {
    room_id: RoomId,
    capability_token: CapabilityToken,
    host_seat_token: HostSeatToken,
    host_seat_claimed: bool,
    max_peers: usize,
    ice_servers: Vec<IceServer>,
    approvals: AdmitApprovalStore,
    lobby: HashMap<PeerId, LobbyEntry>,
    approval_to_peer: HashMap<ApprovalId, PeerId>,
    admitted: HashMap<PeerId, AdmittedEntry>,
    kicked_peers: HashSet<PeerId>,
    revoked_session_digests: HashSet<[u8; 32]>,
    recording: bool,
    logger: Option<Arc<OwoLogger>>,
}

/// Thread-safe knocking-room lobby, Pillar 5 approval gate, and 2–5 peer WebRTC signaling hub.
pub struct SignalingHub {
    state: Mutex<HubState>,
}

impl SignalingHub {
    /// Creates a new `SignalingHub` for an active room session.
    #[must_use]
    pub fn new(
        room_id: RoomId,
        capability_token: CapabilityToken,
        host_seat_token: HostSeatToken,
        max_peers: u8,
        ice_servers: Vec<IceServer>,
        approvals: AdmitApprovalStore,
    ) -> Self {
        const { assert!(REQUIRE_KNOCKING_ROOM) };
        let capped_max = usize::from(max_peers).clamp(2, MAX_PEERS);
        let resolved_ice = if ice_servers.is_empty() {
            resolve_ice_servers(None, &[])
        } else {
            ice_servers
        };
        Self {
            state: Mutex::new(HubState {
                room_id,
                capability_token,
                host_seat_token,
                host_seat_claimed: false,
                max_peers: capped_max,
                ice_servers: resolved_ice,
                approvals,
                lobby: HashMap::new(),
                approval_to_peer: HashMap::new(),
                admitted: HashMap::new(),
                kicked_peers: HashSet::new(),
                revoked_session_digests: HashSet::new(),
                recording: false,
                logger: None,
            }),
        }
    }

    /// Attaches an explicit [`OwoLogger`] to this hub (defaults to [`OwoLogger::global()`]).
    #[must_use]
    pub fn with_logger(self, logger: Arc<OwoLogger>) -> Self {
        if let Ok(mut st) = self.state.lock() {
            st.logger = Some(logger);
        }
        self
    }

    /// Processes a single deserialized [`ClientMessage`] from a WebSocket connection.
    ///
    /// Returns `true` if the connection was signalled to close via `sink.close(...)`.
    pub fn handle_client_message(
        &self,
        conn_peer: &mut Option<PeerId>,
        msg: ClientMessage,
        client_ip: IpAddr,
        user_agent: Option<&str>,
        sink: &PeerSink,
        now: Instant,
    ) -> bool {
        let Ok(mut st) = self.state.lock() else {
            sink.close(WS_CLOSE_GOING_AWAY, "internal error");
            return true;
        };

        if let Some(pid) = *conn_peer
            && st.kicked_peers.contains(&pid)
        {
            sink.close(WS_CLOSE_KICKED, "kicked");
            return true;
        }

        match msg {
            ClientMessage::HostJoin {
                ref host_seat_token,
                ref display_name,
            } => handle_host_join(&mut st, conn_peer, host_seat_token, display_name, sink),
            ClientMessage::Knock {
                ref capability_token,
                ref display_name,
            } => handle_knock(
                &mut st,
                conn_peer,
                capability_token,
                display_name,
                KnockClientMeta {
                    ip: client_ip,
                    user_agent,
                },
                sink,
                now,
            ),
            ClientMessage::SignalOffer { ref to, ref sdp } => {
                handle_signal_relay(&st, *conn_peer, to, "offer", sink, |from| {
                    ServerMessage::SignalOffer {
                        from,
                        sdp: sdp.clone(),
                    }
                });
                false
            }
            ClientMessage::SignalAnswer { ref to, ref sdp } => {
                handle_signal_relay(&st, *conn_peer, to, "answer", sink, |from| {
                    ServerMessage::SignalAnswer {
                        from,
                        sdp: sdp.clone(),
                    }
                });
                false
            }
            ClientMessage::SignalIce {
                ref to,
                ref candidate,
                ref sdp_mid,
                sdp_m_line_index,
            } => {
                handle_signal_relay(&st, *conn_peer, to, "ice", sink, |from| {
                    ServerMessage::SignalIce {
                        from,
                        candidate: candidate.clone(),
                        sdp_mid: sdp_mid.clone(),
                        sdp_m_line_index,
                    }
                });
                false
            }
            ClientMessage::Resume { ref session_token } => {
                handle_resume(&st, session_token, sink);
                true
            }
        }
    }

    /// Host Pillar 5 approval: atomically consumes `approval_id`, transitions the knocking
    /// peer `Knocking -> Admitted`, delivers scoped `session_token` + `ice_servers` + current
    /// peer list, and broadcasts `PeerJoined` to existing admitted peers.
    pub fn admit_peer(
        &self,
        approval_id: ApprovalId,
        now: Instant,
    ) -> Result<PeerId, SignalingError> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| SignalingError::LockPoisoned)?;

        let Some(&peer_id) = st.approval_to_peer.get(&approval_id) else {
            return match st.approvals.get(approval_id).map(|c| c.state) {
                Some(ApprovalCardState::Expired) => {
                    Err(SignalingError::Approval(ApprovalError::Expired))
                }
                Some(state @ (ApprovalCardState::Approved | ApprovalCardState::Denied)) => {
                    Err(SignalingError::Approval(ApprovalError::AlreadyConsumed {
                        state,
                    }))
                }
                _ => Err(SignalingError::Approval(ApprovalError::NotFound)),
            };
        };

        check_admitted_capacity(st.admitted.len(), st.max_peers)?;

        let payload_bytes = {
            let Some(entry) = st.lobby.get(&peer_id) else {
                return Err(SignalingError::PeerNotFound(peer_id));
            };
            validate_peer_transition(PeerState::Knocking, PeerState::Admitted)?;
            AdmitPeerPayload::new(
                st.room_id,
                entry.peer_id,
                &entry.display_name,
                entry.client_ip,
            )
            .to_canonical_bytes()?
        };

        // Atomic BLAKE3-bound single-use consumption.
        let _approved_card =
            st.approvals
                .approve(approval_id, ACTION_ADMIT_PEER, &payload_bytes, now)?;

        let Some(entry) = st.lobby.remove(&peer_id) else {
            return Err(SignalingError::PeerNotFound(peer_id));
        };
        st.approval_to_peer.remove(&approval_id);

        let session_token = SessionToken::generate()?;
        let encoded_session_token = session_token.encode();

        let existing_peers: Vec<PeerSummary> =
            st.admitted.values().map(AdmittedEntry::summary).collect();
        let ice_servers = st.ice_servers.clone();

        let admitted_entry = AdmittedEntry {
            peer_id,
            display_name: entry.display_name,
            role: PeerRole::Guest,
            session_token,
            sink: entry.sink,
        };
        let new_summary = admitted_entry.summary();

        admitted_entry.sink.send(ServerMessage::Admitted {
            peer_id,
            session_token: encoded_session_token.as_str().to_owned(),
            ice_servers,
            peers: existing_peers,
        });
        if st.recording {
            admitted_entry
                .sink
                .send(ServerMessage::RecordingStatus { recording: true });
        }

        for other in st.admitted.values() {
            other.sink.send(ServerMessage::PeerJoined {
                peer: new_summary.clone(),
            });
        }

        st.admitted.insert(peer_id, admitted_entry);
        emit_signaling_log(
            st.logger.as_deref(),
            LogLevel::Info,
            Some(st.room_id),
            "peer.admitted",
            || {
                let mut fields = Map::new();
                fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                fields.insert(
                    "approval_id".to_owned(),
                    Value::String(approval_id.to_string()),
                );
                fields.insert("role".to_owned(), Value::String("guest".to_owned()));
                fields
            },
        );
        Ok(peer_id)
    }

    /// Host Pillar 5 denial: atomically consumes `approval_id`, removes the knocking peer,
    /// and closes their WebSocket immediately with code `4003`.
    pub fn deny_peer(
        &self,
        approval_id: ApprovalId,
        now: Instant,
    ) -> Result<PeerId, SignalingError> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| SignalingError::LockPoisoned)?;
        let _denied = st.approvals.deny(approval_id, now)?;
        let Some(peer_id) = st.approval_to_peer.remove(&approval_id) else {
            return Err(SignalingError::Approval(ApprovalError::NotFound));
        };
        if let Some(entry) = st.lobby.remove(&peer_id) {
            validate_peer_transition(PeerState::Knocking, PeerState::Kicked)?;
            st.kicked_peers.insert(peer_id);
            entry
                .sink
                .close(WS_CLOSE_ADMISSION_DENIED, "admission denied");
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Info,
                Some(st.room_id),
                "peer.denied",
                || {
                    let mut fields = Map::new();
                    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                    fields.insert(
                        "approval_id".to_owned(),
                        Value::String(approval_id.to_string()),
                    );
                    fields
                },
            );
        }
        Ok(peer_id)
    }

    /// Instant kill-switch: revokes `peer_id`'s `session_token`, transitions state to `Kicked`,
    /// closes their WebSocket immediately with code `4008`, blocks any subsequent messages,
    /// and broadcasts `PeerLeft` to remaining admitted peers.
    pub fn kick_peer(&self, peer_id: PeerId) -> Result<(), SignalingError> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| SignalingError::LockPoisoned)?;

        if let Some(entry) = st.admitted.remove(&peer_id) {
            validate_peer_transition(PeerState::Admitted, PeerState::Kicked)?;
            st.revoked_session_digests
                .insert(entry.session_token.revocation_digest());
            st.kicked_peers.insert(peer_id);
            entry.sink.close(WS_CLOSE_KICKED, "kicked by host");
            for other in st.admitted.values() {
                other.sink.send(ServerMessage::PeerLeft {
                    peer_id,
                    reason: PeerLeaveReason::Kicked,
                });
            }
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Info,
                Some(st.room_id),
                "peer.kicked",
                || {
                    let mut fields = Map::new();
                    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                    fields.insert("was_admitted".to_owned(), Value::Bool(true));
                    fields
                },
            );
            return Ok(());
        }

        if let Some(entry) = st.lobby.remove(&peer_id) {
            validate_peer_transition(PeerState::Knocking, PeerState::Kicked)?;
            st.approval_to_peer.remove(&entry.approval_id);
            let _ = st.approvals.deny(entry.approval_id, Instant::now());
            st.kicked_peers.insert(peer_id);
            entry.sink.close(WS_CLOSE_KICKED, "kicked by host");
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Info,
                Some(st.room_id),
                "peer.kicked",
                || {
                    let mut fields = Map::new();
                    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                    fields.insert("was_admitted".to_owned(), Value::Bool(false));
                    fields
                },
            );
            return Ok(());
        }

        Err(SignalingError::PeerNotFound(peer_id))
    }

    /// Expires all pending knocks whose `120s` Pillar 5 approval TTL has elapsed, closing
    /// their WebSockets with `4003`.
    pub fn expire_pending_knocks(&self, now: Instant) -> Vec<PeerId> {
        let Ok(mut st) = self.state.lock() else {
            return Vec::new();
        };
        expire_pending_knocks_locked(&mut st, now)
    }

    /// Cleans up a peer upon WebSocket disconnect (broadcasting `PeerLeft` only if admitted,
    /// and consuming any orphaned pending Pillar 5 card if knocking).
    pub fn on_disconnect(&self, peer_id: PeerId) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if let Some(entry) = st.lobby.remove(&peer_id) {
            st.approval_to_peer.remove(&entry.approval_id);
            let _ = st.approvals.deny(entry.approval_id, Instant::now());
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Info,
                Some(st.room_id),
                "peer.disconnected",
                || {
                    let mut fields = Map::new();
                    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                    fields.insert("was_admitted".to_owned(), Value::Bool(false));
                    fields
                },
            );
            return;
        }
        if let Some(entry) = st.admitted.remove(&peer_id) {
            st.revoked_session_digests
                .insert(entry.session_token.revocation_digest());
            for other in st.admitted.values() {
                other.sink.send(ServerMessage::PeerLeft {
                    peer_id,
                    reason: PeerLeaveReason::Disconnected,
                });
            }
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Info,
                Some(st.room_id),
                "peer.disconnected",
                || {
                    let mut fields = Map::new();
                    fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
                    fields.insert("was_admitted".to_owned(), Value::Bool(true));
                    fields
                },
            );
        }
    }

    /// Returns a snapshot of currently pending knocking peers.
    #[must_use]
    pub fn pending_knocks(&self) -> Vec<PendingKnockInfo> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |st| {
                st.lobby
                    .values()
                    .map(|e| PendingKnockInfo {
                        peer_id: e.peer_id,
                        approval_id: e.approval_id,
                        display_name: e.display_name.as_str().to_owned(),
                        client_ip: e.client_ip,
                    })
                    .collect()
            },
        )
    }

    /// Returns a snapshot of currently admitted peers.
    #[must_use]
    pub fn admitted_peers(&self) -> Vec<PeerSummary> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |st| st.admitted.values().map(AdmittedEntry::summary).collect(),
        )
    }

    /// Broadcasts `OwO Speak` recording state to all admitted peers.
    pub fn set_recording_state(&self, recording: bool) {
        const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        st.recording = recording;
        for peer in st.admitted.values() {
            peer.sink.send(ServerMessage::RecordingStatus { recording });
        }
        emit_signaling_log(
            st.logger.as_deref(),
            LogLevel::Info,
            Some(st.room_id),
            "recording.status_changed",
            || {
                let mut fields = Map::new();
                fields.insert("recording".to_owned(), Value::Bool(recording));
                fields
            },
        );
    }

    /// Returns whether local `OwO Speak` recording is currently active for this room.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.state.lock().is_ok_and(|st| st.recording)
    }

    /// Inspects a staged Pillar 5 approval card by ID.
    #[must_use]
    pub fn approval_card(&self, id: ApprovalId) -> Option<ApprovalCard> {
        self.state
            .lock()
            .ok()
            .and_then(|st| st.approvals.get(id).cloned())
    }

    /// Returns the total number of Pillar 5 approval cards staged during this session.
    #[must_use]
    pub fn total_staged_approvals(&self) -> usize {
        self.state
            .lock()
            .map_or(0, |st| st.approvals.total_staged())
    }

    /// Checks whether a `SessionToken` has been revoked (e.g. via `kick_peer`).
    #[must_use]
    pub fn is_session_token_revoked(&self, token: &SessionToken) -> bool {
        let digest = token.revocation_digest();
        self.state
            .lock()
            .is_ok_and(|st| st.revoked_session_digests.contains(&digest))
    }

    /// Validates that a peer's `SessionToken` is currently active and not revoked.
    #[must_use]
    pub fn verify_active_session_token(&self, peer_id: PeerId, token: &SessionToken) -> bool {
        let digest = token.revocation_digest();
        self.state.lock().is_ok_and(|st| {
            if st.revoked_session_digests.contains(&digest) {
                return false;
            }
            st.admitted
                .get(&peer_id)
                .is_some_and(|entry| entry.session_token.verify(token))
        })
    }
}

fn expire_pending_knocks_locked(st: &mut HubState, now: Instant) -> Vec<PeerId> {
    let expired_cards = st.approvals.expire_stale(now);
    let mut expired_peers = Vec::with_capacity(expired_cards.len());
    for card in expired_cards {
        if let Some(peer_id) = st.approval_to_peer.remove(&card.approval_id)
            && let Some(entry) = st.lobby.remove(&peer_id)
        {
            entry.sink.close(WS_CLOSE_ADMISSION_DENIED, "knock expired");
            expired_peers.push(peer_id);
        }
    }
    expired_peers
}

fn handle_host_join(
    st: &mut HubState,
    conn_peer: &mut Option<PeerId>,
    raw_token: &str,
    raw_display_name: &str,
    sink: &PeerSink,
) -> bool {
    if conn_peer.is_some() {
        sink.send(ServerMessage::Error {
            code: "already_joined".to_owned(),
            message: "connection already registered".to_owned(),
        });
        return false;
    }

    if !HostSeatToken::parse(raw_token).is_ok_and(|c| st.host_seat_token.verify(&c)) {
        emit_signaling_log(
            st.logger.as_deref(),
            LogLevel::Warn,
            Some(st.room_id),
            "peer.host_join_rejected",
            || {
                let mut fields = Map::new();
                fields.insert(
                    "reason".to_owned(),
                    Value::String("invalid_host_seat_token".to_owned()),
                );
                fields
            },
        );
        sink.close(WS_CLOSE_UNAUTHORIZED, "invalid host seat token");
        return true;
    }
    if st.host_seat_claimed {
        emit_signaling_log(
            st.logger.as_deref(),
            LogLevel::Warn,
            Some(st.room_id),
            "peer.host_join_rejected",
            || {
                let mut fields = Map::new();
                fields.insert(
                    "reason".to_owned(),
                    Value::String("host_seat_already_occupied".to_owned()),
                );
                fields
            },
        );
        sink.close(WS_CLOSE_UNAUTHORIZED, "host seat already occupied");
        return true;
    }

    let display_name = match DisplayName::parse(raw_display_name) {
        Ok(name) => name,
        Err(err) => {
            sink.send(ServerMessage::Error {
                code: "invalid_display_name".to_owned(),
                message: err.to_string(),
            });
            return false;
        }
    };

    if check_admitted_capacity(st.admitted.len(), st.max_peers).is_err() {
        sink.close(WS_CLOSE_CAPACITY, "room full");
        return true;
    }

    let (Ok(peer_id), Ok(session_token)) = (PeerId::generate(), SessionToken::generate()) else {
        sink.close(WS_CLOSE_GOING_AWAY, "rng failure");
        return true;
    };

    let encoded_session_token = session_token.encode();
    let existing_peers: Vec<PeerSummary> =
        st.admitted.values().map(AdmittedEntry::summary).collect();
    let ice_servers = st.ice_servers.clone();

    let host_entry = AdmittedEntry {
        peer_id,
        display_name,
        role: PeerRole::Host,
        session_token,
        sink: sink.clone(),
    };
    let host_summary = host_entry.summary();

    sink.send(ServerMessage::Admitted {
        peer_id,
        session_token: encoded_session_token.as_str().to_owned(),
        ice_servers,
        peers: existing_peers,
    });
    if st.recording {
        sink.send(ServerMessage::RecordingStatus { recording: true });
    }

    for other in st.admitted.values() {
        other.sink.send(ServerMessage::PeerJoined {
            peer: host_summary.clone(),
        });
    }

    st.host_seat_claimed = true;
    st.admitted.insert(peer_id, host_entry);
    *conn_peer = Some(peer_id);
    emit_signaling_log(
        st.logger.as_deref(),
        LogLevel::Info,
        Some(st.room_id),
        "peer.host_joined",
        || {
            let mut fields = Map::new();
            fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
            fields.insert("role".to_owned(), Value::String("host".to_owned()));
            fields
        },
    );
    false
}

struct KnockClientMeta<'a> {
    ip: IpAddr,
    user_agent: Option<&'a str>,
}

fn handle_knock(
    st: &mut HubState,
    conn_peer: &mut Option<PeerId>,
    raw_capability_token: &str,
    raw_display_name: &str,
    client: KnockClientMeta<'_>,
    sink: &PeerSink,
    now: Instant,
) -> bool {
    if conn_peer.is_some() {
        sink.send(ServerMessage::Error {
            code: "already_knocking".to_owned(),
            message: "connection already registered".to_owned(),
        });
        return false;
    }

    // Constant-time capability_token verification BEFORE allocating any lobby slot or
    // staging any Pillar 5 approval card (prevents unauthenticated Funnel card-spam DoS).
    if !CapabilityToken::parse(raw_capability_token).is_ok_and(|c| st.capability_token.verify(&c)) {
        emit_signaling_log(
            st.logger.as_deref(),
            LogLevel::Warn,
            Some(st.room_id),
            "peer.knock_rejected",
            || {
                let mut fields = Map::new();
                fields.insert(
                    "reason".to_owned(),
                    Value::String("invalid_capability_token".to_owned()),
                );
                fields
            },
        );
        sink.close(WS_CLOSE_UNAUTHORIZED, "invalid capability token");
        return true;
    }

    let display_name = match DisplayName::parse(raw_display_name) {
        Ok(name) => name,
        Err(err) => {
            sink.send(ServerMessage::Error {
                code: "invalid_display_name".to_owned(),
                message: err.to_string(),
            });
            return false;
        }
    };

    // Reclaim any TTL-expired lobby slots before checking MAX_LOBBY_WAITERS.
    let _ = expire_pending_knocks_locked(st, now);

    if check_lobby_capacity(st.lobby.len()).is_err() {
        sink.close(WS_CLOSE_CAPACITY, "lobby full");
        return true;
    }

    let Ok(peer_id) = PeerId::generate() else {
        sink.close(WS_CLOSE_GOING_AWAY, "rng failure");
        return true;
    };

    let Ok(card) = st.approvals.stage_admit_peer(
        st.room_id,
        peer_id,
        &display_name,
        client.ip,
        client.user_agent,
        now,
    ) else {
        sink.close(WS_CLOSE_GOING_AWAY, "approval staging failed");
        return true;
    };

    let approval_id = card.approval_id;
    st.lobby.insert(
        peer_id,
        LobbyEntry {
            peer_id,
            display_name,
            client_ip: client.ip,
            approval_id,
            sink: sink.clone(),
        },
    );
    st.approval_to_peer.insert(approval_id, peer_id);
    *conn_peer = Some(peer_id);

    // Pre-admission response: ZERO exposure of peers, peer count, SDP, or ICE servers.
    sink.send(ServerMessage::LobbyWaiting {
        peer_id,
        approval_id,
    });
    emit_signaling_log(
        st.logger.as_deref(),
        LogLevel::Info,
        Some(st.room_id),
        "peer.knock_received",
        || {
            let mut fields = Map::new();
            fields.insert("peer_id".to_owned(), Value::String(peer_id.to_string()));
            fields.insert(
                "approval_id".to_owned(),
                Value::String(approval_id.to_string()),
            );
            fields
        },
    );
    false
}

fn handle_signal_relay<F>(
    st: &HubState,
    conn_peer: Option<PeerId>,
    raw_to: &str,
    kind: &'static str,
    sender_sink: &PeerSink,
    build_msg: F,
) where
    F: FnOnce(PeerId) -> ServerMessage,
{
    let Some(from_id) = conn_peer else {
        sender_sink.send(ServerMessage::Error {
            code: "not_admitted".to_owned(),
            message: "peer must be admitted before signaling".to_owned(),
        });
        return;
    };
    if !st.admitted.contains_key(&from_id) {
        sender_sink.send(ServerMessage::Error {
            code: "not_admitted".to_owned(),
            message: "peer must be admitted before signaling".to_owned(),
        });
        return;
    }

    let Ok(target_id) = PeerId::parse(raw_to) else {
        sender_sink.send(ServerMessage::Error {
            code: "invalid_target".to_owned(),
            message: "invalid target peer_id".to_owned(),
        });
        return;
    };
    if target_id == from_id {
        sender_sink.send(ServerMessage::Error {
            code: "invalid_target".to_owned(),
            message: "cannot relay signaling message to self".to_owned(),
        });
        return;
    }

    let Some(target) = st.admitted.get(&target_id) else {
        sender_sink.send(ServerMessage::Error {
            code: "unknown_peer".to_owned(),
            message: "target peer is not admitted".to_owned(),
        });
        return;
    };

    target.sink.send(build_msg(from_id));
    emit_signaling_log(
        st.logger.as_deref(),
        LogLevel::Debug,
        Some(st.room_id),
        "signaling.relay",
        || {
            let mut fields = Map::new();
            fields.insert("from".to_owned(), Value::String(from_id.to_string()));
            fields.insert("to".to_owned(), Value::String(target_id.to_string()));
            fields.insert("kind".to_owned(), Value::String(kind.to_owned()));
            fields
        },
    );
}

fn handle_resume(st: &HubState, raw_token: &str, sink: &PeerSink) {
    if let Ok(token) = SessionToken::parse(raw_token) {
        let digest = token.revocation_digest();
        if st.revoked_session_digests.contains(&digest) {
            emit_signaling_log(
                st.logger.as_deref(),
                LogLevel::Warn,
                Some(st.room_id),
                "peer.resume_rejected",
                || {
                    let mut fields = Map::new();
                    fields.insert(
                        "reason".to_owned(),
                        Value::String("revoked_session_token".to_owned()),
                    );
                    fields
                },
            );
            sink.close(WS_CLOSE_KICKED, "session token revoked");
            return;
        }
    }
    emit_signaling_log(
        st.logger.as_deref(),
        LogLevel::Warn,
        Some(st.room_id),
        "peer.resume_rejected",
        || {
            let mut fields = Map::new();
            fields.insert(
                "reason".to_owned(),
                Value::String("invalid_session_token".to_owned()),
            );
            fields
        },
    );
    sink.close(WS_CLOSE_UNAUTHORIZED, "invalid session token");
}

/// Runs a single WebSocket signaling connection with integrated heartbeat (`25s`/`10s`),
/// `64 KiB` frame enforcement (`1009`), room teardown (`1001`), and non-droppable
/// out-of-band `4001`/`4003`/`4008`/`4009` close signaling.
pub async fn run_signaling_session(
    mut socket: WebSocket,
    cfg: HeartbeatConfig,
    mut shutdown_rx: watch::Receiver<bool>,
    hub: Arc<SignalingHub>,
    client_ip: IpAddr,
    user_agent: Option<String>,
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

    let (peer_sink, mut outbound_rx, mut close_rx) = PeerSink::channel();
    let mut conn_peer: Option<PeerId> = None;

    let ping_interval = cfg.ping_interval.max(Duration::from_millis(1));
    let pong_timeout = cfg.pong_timeout.max(Duration::from_millis(1));
    let mut ping_ticker = tokio::time::interval(ping_interval);
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping_ticker.tick().await;

    let mut awaiting_pong = false;
    let pong_sleep = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(pong_sleep);

    let reason = loop {
        tokio::select! {
            biased;

            () = async { let _ = shutdown_rx.wait_for(|&stopped| stopped).await; } => {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: WS_CLOSE_GOING_AWAY,
                        reason: "room closing".into(),
                    })))
                    .await;
                break WsCloseReason::Shutdown;
            }

            // Out-of-band close channel has strictly higher priority than data frames so
            // `kick_peer` (4008) / `deny_peer` (4003) can never be starved by a full queue.
            close_cmd = async {
                let _ = close_rx.wait_for(Option::is_some).await;
                *close_rx.borrow()
            } => {
                if let Some((code, reason)) = close_cmd {
                    let _ = socket
                        .send(Message::Close(Some(CloseFrame {
                            code,
                            reason: reason.into(),
                        })))
                        .await;
                }
                break WsCloseReason::PeerClosed;
            }

            outbound = outbound_rx.recv() => {
                match outbound {
                    Some(msg) => {
                        if let Ok(text) = serde_json::to_string(&msg)
                            && socket.send(Message::Text(text.into())).await.is_err()
                        {
                            break WsCloseReason::TransportError;
                        }
                    }
                    None => break WsCloseReason::Shutdown,
                }
            }

            () = &mut pong_sleep, if awaiting_pong => {
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: WS_CLOSE_GOING_AWAY,
                        reason: "heartbeat timeout".into(),
                    })))
                    .await;
                break WsCloseReason::PongTimeout;
            }

            _ = ping_ticker.tick(), if !awaiting_pong => {
                if socket.send(Message::Ping(b"owo-ping".to_vec().into())).await.is_err() {
                    break WsCloseReason::TransportError;
                }
                awaiting_pong = true;
                pong_sleep.as_mut().reset(TokioInstant::now() + pong_timeout);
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
                            break WsCloseReason::MessageTooBig;
                        }
                        match msg {
                            Message::Pong(_) => {
                                awaiting_pong = false;
                            }
                            Message::Ping(payload) => {
                                if socket.send(Message::Pong(payload)).await.is_err() {
                                    break WsCloseReason::TransportError;
                                }
                            }
                            Message::Close(_) => {
                                break WsCloseReason::PeerClosed;
                            }
                            Message::Text(text) => {
                                match serde_json::from_str::<ClientMessage>(text.as_str()) {
                                    Ok(client_msg) => {
                                        let should_close = hub.handle_client_message(
                                            &mut conn_peer,
                                            client_msg,
                                            client_ip,
                                            user_agent.as_deref(),
                                            &peer_sink,
                                            Instant::now(),
                                        );
                                        if should_close {
                                            let close_cmd = *close_rx.borrow();
                                            if let Some((code, reason)) = close_cmd {
                                                let _ = socket
                                                    .send(Message::Close(Some(CloseFrame {
                                                        code,
                                                        reason: reason.into(),
                                                    })))
                                                    .await;
                                            }
                                            break WsCloseReason::PeerClosed;
                                        }
                                    }
                                    Err(_) => {
                                        let err_msg = ServerMessage::Error {
                                            code: "invalid_message".to_owned(),
                                            message: "malformed or unknown signaling fields".to_owned(),
                                        };
                                        if let Ok(s) = serde_json::to_string(&err_msg)
                                            && socket.send(Message::Text(s.into())).await.is_err()
                                        {
                                            break WsCloseReason::TransportError;
                                        }
                                    }
                                }
                            }
                            Message::Binary(_) => {
                                let err_msg = ServerMessage::Error {
                                    code: "unsupported_frame".to_owned(),
                                    message: "binary frames are not accepted on signaling channel".to_owned(),
                                };
                                if let Ok(s) = serde_json::to_string(&err_msg)
                                    && socket.send(Message::Text(s.into())).await.is_err()
                                {
                                    break WsCloseReason::TransportError;
                                }
                            }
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
                            break WsCloseReason::MessageTooBig;
                        }
                        break WsCloseReason::TransportError;
                    }
                    None => {
                        break WsCloseReason::PeerClosed;
                    }
                }
            }
        }
    };

    if let Some(pid) = conn_peer {
        hub.on_disconnect(pid);
    }
    reason
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_message_deny_unknown_fields_rejects_spoofed_from()
    -> Result<(), Box<dyn std::error::Error>> {
        // Valid SignalOffer without `from` parses cleanly
        let ok_json =
            r#"{"type":"signal_offer","to":"peer_0123456789abcdef0123456789abcdef","sdp":"v=0"}"#;
        let parsed: ClientMessage = serde_json::from_str(ok_json)?;
        assert!(matches!(parsed, ClientMessage::SignalOffer { .. }));

        // Spoofed `from` field MUST be rejected by #[serde(deny_unknown_fields)]
        let spoofed_offer = r#"{"type":"signal_offer","from":"peer_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","to":"peer_0123456789abcdef0123456789abcdef","sdp":"v=0"}"#;
        assert!(serde_json::from_str::<ClientMessage>(spoofed_offer).is_err());

        let spoofed_answer = r#"{"type":"signal_answer","from":"peer_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","to":"peer_0123456789abcdef0123456789abcdef","sdp":"v=0"}"#;
        assert!(serde_json::from_str::<ClientMessage>(spoofed_answer).is_err());

        let spoofed_ice = r#"{"type":"signal_ice","from":"peer_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","to":"peer_0123456789abcdef0123456789abcdef","candidate":"candidate:1"}"#;
        assert!(serde_json::from_str::<ClientMessage>(spoofed_ice).is_err());

        let extra_knock =
            r#"{"type":"knock","capability_token":"abc","display_name":"A","admin":true}"#;
        assert!(serde_json::from_str::<ClientMessage>(extra_knock).is_err());

        let extra_host =
            r#"{"type":"host_join","host_seat_token":"abc","display_name":"H","role":"host"}"#;
        assert!(serde_json::from_str::<ClientMessage>(extra_host).is_err());
        Ok(())
    }

    #[test]
    fn debug_redacts_tokens_and_turn_credentials() -> Result<(), PeerError> {
        let knock = ClientMessage::Knock {
            capability_token: "SUPER_SECRET_CAP_TOKEN".to_owned(),
            display_name: "Alice".to_owned(),
        };
        let dbg_knock = format!("{knock:?}");
        assert!(dbg_knock.contains(REDACTED));
        assert!(!dbg_knock.contains("SUPER_SECRET_CAP_TOKEN"));

        let admitted = ServerMessage::Admitted {
            peer_id: PeerId::generate()?,
            session_token: "SUPER_SECRET_SESSION_TOKEN".to_owned(),
            ice_servers: vec![IceServer {
                urls: vec!["turns:turn.example.net:5349".to_owned()],
                username: Some("u".to_owned()),
                credential: Some(owo_room_core::turn::TurnCredential::new(
                    "SUPER_SECRET_TURN_CRED".to_owned(),
                )),
            }],
            peers: Vec::new(),
        };
        let dbg_admitted = format!("{admitted:?}");
        assert!(dbg_admitted.contains(REDACTED));
        assert!(!dbg_admitted.contains("SUPER_SECRET_SESSION_TOKEN"));
        assert!(!dbg_admitted.contains("SUPER_SECRET_TURN_CRED"));
        Ok(())
    }

    #[test]
    fn default_stun_ice_servers_selected_when_turn_absent_or_disabled() {
        let defaults = resolve_ice_servers(None, &[]);
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].urls.len(), DEFAULT_STUN_SERVERS.len());
        assert!(defaults[0].urls[0].starts_with("stun:"));
        assert!(defaults[0].username.is_none());
        assert!(defaults[0].credential.is_none());

        let custom_stun = vec!["stun:stun.example.net:3478".to_owned()];
        let disabled_turn = TurnConfig::default();
        let resolved = resolve_ice_servers(Some(&disabled_turn), &custom_stun);
        assert_eq!(resolved[0].urls, custom_stun);

        let enabled_turn = TurnConfig {
            enabled: true,
            urls: vec!["turns:turn.example.net:5349".to_owned()],
            username: Some("room-user".to_owned()),
            credential_keychain_service: "dev.constdecimalserrno.owo-room.turn".to_owned(),
        };
        let with_turn = resolve_ice_servers(Some(&enabled_turn), &custom_stun);
        assert_eq!(with_turn[0].urls, vec!["turns:turn.example.net:5349"]);
        assert_eq!(with_turn[0].username.as_deref(), Some("room-user"));
        assert!(with_turn[0].credential.is_none());
    }

    #[test]
    fn recording_state_broadcasts_to_admitted_and_late_joining_peers()
    -> Result<(), Box<dyn std::error::Error>> {
        let room_id = RoomId::generate()?;
        let cap = CapabilityToken::generate()?;
        let host_tok = HostSeatToken::generate()?;
        let hub = SignalingHub::new(
            room_id,
            cap.clone(),
            host_tok.clone(),
            5,
            resolve_ice_servers(None, &[]),
            AdmitApprovalStore::new(),
        );
        assert!(!hub.is_recording());

        let (host_sink, mut host_rx, _host_close) = PeerSink::channel();
        let mut host_peer = None;
        let now = Instant::now();
        hub.handle_client_message(
            &mut host_peer,
            ClientMessage::HostJoin {
                host_seat_token: host_tok.encode().as_str().to_owned(),
                display_name: "Host".to_owned(),
            },
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            None,
            &host_sink,
            now,
        );
        assert!(matches!(
            host_rx.try_recv(),
            Ok(ServerMessage::Admitted { .. })
        ));

        hub.set_recording_state(true);
        assert!(hub.is_recording());
        let host_msg = host_rx.try_recv().ok();
        assert_eq!(
            host_msg,
            Some(ServerMessage::RecordingStatus { recording: true })
        );
        if let Some(ref msg) = host_msg {
            let wire = serde_json::to_string(msg)?;
            assert_eq!(wire, r#"{"type":"recording_status","recording":true}"#);
            assert!(!wire.contains("transcript"));
            assert!(!wire.contains("record_id"));
            assert!(!wire.contains("source"));
        }

        // Late-joining guest receives RecordingStatus immediately upon admission.
        let (guest_sink, mut guest_rx, _guest_close) = PeerSink::channel();
        let mut guest_peer = None;
        hub.handle_client_message(
            &mut guest_peer,
            ClientMessage::Knock {
                capability_token: cap.encode().as_str().to_owned(),
                display_name: "Guest".to_owned(),
            },
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            None,
            &guest_sink,
            now,
        );
        let Ok(ServerMessage::LobbyWaiting { approval_id, .. }) = guest_rx.try_recv() else {
            return Err("expected LobbyWaiting".into());
        };
        let _ = hub.admit_peer(approval_id, now)?;
        assert!(matches!(
            guest_rx.try_recv(),
            Ok(ServerMessage::Admitted { .. })
        ));
        assert_eq!(
            guest_rx.try_recv().ok(),
            Some(ServerMessage::RecordingStatus { recording: true })
        );

        // Clearing recording broadcasts `{"type":"recording_status","recording":false}` to all peers.
        assert!(matches!(
            host_rx.try_recv(),
            Ok(ServerMessage::PeerJoined { .. })
        ));
        hub.set_recording_state(false);
        assert!(!hub.is_recording());
        assert_eq!(
            host_rx.try_recv().ok(),
            Some(ServerMessage::RecordingStatus { recording: false })
        );
        assert_eq!(
            guest_rx.try_recv().ok(),
            Some(ServerMessage::RecordingStatus { recording: false })
        );
        Ok(())
    }

    #[test]
    fn remote_guest_recording_control_frames_rejected_fail_closed() {
        for forbidden in [
            r#"{"type":"speak_meeting_start"}"#,
            r#"{"type":"speak_meeting_stop"}"#,
            r#"{"type":"recording_status","recording":true}"#,
            r#"{"type":"recording_status","recording":false}"#,
        ] {
            let parsed: Result<ClientMessage, _> = serde_json::from_str(forbidden);
            assert!(
                parsed.is_err(),
                "remote guest frame must be rejected fail-closed: {forbidden}"
            );
        }
    }
}
