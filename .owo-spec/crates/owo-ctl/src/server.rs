//! Synchronous bidirectional `owo-ctl` SemVer 2.0.0 server session primitives, `hello`
//! negotiation, and optional 1-release `legacy_v1` dual-accept bridge.

use std::io::{Read, Write};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::codec::{read_frame, write_frame};
use crate::error::{CtlError, ErrorObject};
use crate::model::{
    ClientIdentity, Envelope, HelloParams, HelloResult, HelloSnapshot, PeerRole,
    default_max_frame_bytes,
};
use crate::peer::VerifiedPeer;
use crate::version::{
    LEGACY_V1_VERSION_STR, ProtocolCompat, ProtocolVersion, UnsupportedVersionData, negotiate,
};
use crate::{
    LIVENESS_TIMEOUT_MS, MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, PING_INTERVAL_MS, PROTOCOL_NAME,
    PROTOCOL_VERSION,
};

/// Server-side `hello` handshake configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub daemon_version: String,
    pub protocol_version: ProtocolVersion,
    pub min_protocol_version: ProtocolVersion,
    /// Optional 1-release migration bridge accepting legacy integer `protocol_version: 1` peers.
    /// Defaults to `false` (fail-closed).
    pub allow_legacy_v1: bool,
    pub max_frame_bytes: u32,
    pub ping_interval_ms: u64,
    pub idle_timeout_ms: u64,
    pub capabilities: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: PROTOCOL_VERSION,
            min_protocol_version: MIN_PROTOCOL_VERSION,
            allow_legacy_v1: false,
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            ping_interval_ms: PING_INTERVAL_MS,
            idle_timeout_ms: LIVENESS_TIMEOUT_MS,
            capabilities: vec![
                "registry".into(),
                "state".into(),
                "config.get".into(),
                "config.set".into(),
                "config.fanout".into(),
                "theme.fanout".into(),
                "updates".into(),
                "events".into(),
                "jobs".into(),
                "ui".into(),
                "components".into(),
                "approvals".into(),
            ],
        }
    }
}

/// Wire shape sent by legacy integer v1 peers during the 1-release `allow_legacy_v1` bridge.
/// Frozen v1 format retains `deny_unknown_fields` to prevent field smuggling across the bridge.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV1HelloParams {
    protocol: String,
    #[allow(dead_code)]
    protocol_version: u32,
    min_version: u32,
    #[serde(default = "default_max_frame_bytes")]
    max_frame_bytes: u32,
    role: PeerRole,
    client: ClientIdentity,
    #[serde(default)]
    capabilities: Vec<String>,
}

/// Pure SemVer 2.0.0 `hello` version and frame-size negotiation (`SPEC.md` §6.1).
///
/// Fails closed with [`CtlError::UnsupportedVersion`] carrying structured
/// [`UnsupportedVersionData`] on `MAJOR` mismatch or when
/// `min(client, server) < max(client_min, server_min)`.
pub fn negotiate_hello(
    config: &ServerConfig,
    hello: &HelloParams,
    session_id: String,
    snapshot: HelloSnapshot,
) -> Result<HelloResult, CtlError> {
    hello.validate()?;
    let (negotiated, compat) = negotiate(
        hello.protocol_version,
        hello.min_protocol_version,
        config.protocol_version,
        config.min_protocol_version,
    )
    .map_err(CtlError::UnsupportedVersion)?;

    let negotiated_max = hello
        .max_frame_bytes
        .min(config.max_frame_bytes)
        .min(MAX_FRAME_BYTES as u32);
    let res = HelloResult {
        protocol: PROTOCOL_NAME.to_owned(),
        negotiated_protocol_version: negotiated,
        server_protocol_version: config.protocol_version,
        server_min_protocol_version: config.min_protocol_version,
        protocol_compat: Some(compat),
        daemon_version: config.daemon_version.clone(),
        session_id,
        max_frame_bytes: negotiated_max,
        ping_interval_ms: config.ping_interval_ms,
        idle_timeout_ms: config.idle_timeout_ms,
        capabilities: config.capabilities.clone(),
        snapshot,
    };
    res.validate()?;
    Ok(res)
}

/// Bidirectional `owo-ctl` server-side session using even request IDs (`2, 4, 6, ...`).
pub struct CtlServerSession<S> {
    stream: S,
    peer: VerifiedPeer,
    next_id: u64,
    max_frame_bytes: usize,
    handshaken: bool,
    peer_protocol_version: Option<String>,
    negotiated_protocol_version: Option<String>,
    protocol_compat: ProtocolCompat,
}

impl<S: Read + Write> CtlServerSession<S> {
    /// Wraps an accepted and kernel-verified transport stream.
    #[must_use]
    pub fn new(stream: S, peer: VerifiedPeer) -> Self {
        Self {
            stream,
            peer,
            next_id: 2,
            max_frame_bytes: MAX_FRAME_BYTES,
            handshaken: false,
            peer_protocol_version: None,
            negotiated_protocol_version: None,
            protocol_compat: ProtocolCompat::Unknown,
        }
    }

    /// Returns the kernel-verified peer credentials bound to this session.
    #[must_use]
    pub fn peer(&self) -> &VerifiedPeer {
        &self.peer
    }

    /// Returns the negotiated maximum frame size in bytes.
    #[must_use]
    pub const fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    /// Returns whether the mandatory `hello` handshake has completed.
    #[must_use]
    pub const fn is_handshaken(&self) -> bool {
        self.handshaken
    }

    /// Returns the peer's advertised protocol version string (or `"1.0.0-legacy"` if bridged).
    #[must_use]
    pub fn peer_protocol_version(&self) -> Option<&str> {
        self.peer_protocol_version.as_deref()
    }

    /// Returns the negotiated protocol version string (or `"1.0.0-legacy"` if bridged).
    #[must_use]
    pub fn negotiated_protocol_version(&self) -> Option<&str> {
        self.negotiated_protocol_version.as_deref()
    }

    /// Returns the [`ProtocolCompat`] verdict computed during `hello`.
    #[must_use]
    pub const fn protocol_compat(&self) -> ProtocolCompat {
        self.protocol_compat
    }

    /// Consumes the session and returns the underlying stream.
    #[must_use]
    pub fn into_inner(self) -> S {
        self.stream
    }

    /// Allocates the next even daemon-initiated request ID (`2, 4, 6, ...`).
    pub fn next_request_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(2);
        id
    }

    /// Enforces mandatory frame #1 `hello` handshake, replying with `ResOk` or fail-closed `ResErr`.
    ///
    /// Supports both SemVer 2.0.0 `hello` payloads and the optional 1-release `allow_legacy_v1`
    /// integer `protocol_version: 1` bridge.
    pub fn accept_hello(
        &mut self,
        config: &ServerConfig,
        session_id: String,
        snapshot: HelloSnapshot,
    ) -> Result<HelloParams, CtlError> {
        let first = read_frame(&mut self.stream, self.max_frame_bytes)?;
        let (req_id, params) = match first {
            Envelope::Req { id, method, params } if method == "hello" => (id, params),
            Envelope::Req { id, .. } => {
                let err = CtlError::HandshakeRequired;
                let _ = self.send_response_err(id, err.to_error_object());
                return Err(err);
            }
            _ => {
                return Err(CtlError::HandshakeRequired);
            }
        };

        if let Some(Value::Number(num)) = params.get("protocol_version") {
            return self.accept_legacy_v1_hello(req_id, num.as_u64(), params, config, session_id, snapshot);
        }

        if params.contains_key("min_version") {
            let err = CtlError::InvalidParams(
                "legacy 'min_version' is forbidden in SemVer 2.0.0 hello; use 'min_protocol_version'"
                    .into(),
            );
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        let hello: HelloParams = match serde_json::from_value(Value::Object(params)) {
            Ok(parsed) => parsed,
            Err(parse_err) => {
                let err = CtlError::InvalidParams(format!("invalid hello params: {parse_err}"));
                let _ = self.send_response_err(req_id, err.to_error_object());
                return Err(err);
            }
        };

        let result = match negotiate_hello(config, &hello, session_id, snapshot) {
            Ok(res) => res,
            Err(err) => {
                let _ = self.send_response_err(req_id, err.to_error_object());
                return Err(err);
            }
        };

        let res_val = serde_json::to_value(&result)
            .map_err(|err| CtlError::InvalidFrame(format!("serialize hello result: {err}")))?;
        let Value::Object(res_map) = res_val else {
            return Err(CtlError::InvalidFrame(
                "hello result did not serialize to object".into(),
            ));
        };

        self.send_response_ok(req_id, res_map)?;
        self.max_frame_bytes = (result.max_frame_bytes as usize).min(MAX_FRAME_BYTES);
        self.peer_protocol_version = Some(hello.protocol_version.to_string());
        self.negotiated_protocol_version = Some(result.negotiated_protocol_version.to_string());
        self.protocol_compat = result.protocol_compat.unwrap_or(ProtocolCompat::Current);
        self.handshaken = true;
        Ok(hello)
    }

    fn accept_legacy_v1_hello(
        &mut self,
        req_id: u64,
        proto_int: Option<u64>,
        params: Map<String, Value>,
        config: &ServerConfig,
        session_id: String,
        snapshot: HelloSnapshot,
    ) -> Result<HelloParams, CtlError> {
        // Reject mixed SemVer + legacy integer fields or non-1 integers fail-closed.
        if proto_int != Some(1) || params.contains_key("min_protocol_version") {
            let err = CtlError::InvalidParams(
                "protocol_version must be a SemVer MAJOR.MINOR.PATCH string".into(),
            );
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        let legacy: LegacyV1HelloParams = match serde_json::from_value(Value::Object(params)) {
            Ok(parsed) => parsed,
            Err(parse_err) => {
                let err =
                    CtlError::InvalidParams(format!("invalid legacy v1 hello params: {parse_err}"));
                let _ = self.send_response_err(req_id, err.to_error_object());
                return Err(err);
            }
        };

        if legacy.min_version != 1 {
            let err = CtlError::InvalidParams("invalid legacy v1 min_version".into());
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        let synthesized = HelloParams {
            protocol: legacy.protocol,
            protocol_version: ProtocolVersion::new(1, 0, 0),
            min_protocol_version: ProtocolVersion::new(1, 0, 0),
            spec_version: None,
            max_frame_bytes: legacy.max_frame_bytes,
            role: legacy.role,
            client: legacy.client,
            capabilities: legacy.capabilities,
        };
        if let Err(err) = synthesized.validate() {
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        if !config.allow_legacy_v1 {
            let err = CtlError::UnsupportedVersion(UnsupportedVersionData::new(
                config.protocol_version.to_string(),
                config.min_protocol_version.to_string(),
                LEGACY_V1_VERSION_STR,
            ));
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        let negotiated_max = synthesized
            .max_frame_bytes
            .min(config.max_frame_bytes)
            .min(MAX_FRAME_BYTES as u32);
        // Validate server response invariants (session_id, daemon_version, negotiated_max, timeouts, caps)
        // via HelloResult::validate() before sending the legacy v1 wire reply.
        let check_res = HelloResult {
            protocol: PROTOCOL_NAME.to_owned(),
            negotiated_protocol_version: config.protocol_version,
            server_protocol_version: config.protocol_version,
            server_min_protocol_version: config.min_protocol_version,
            protocol_compat: Some(ProtocolCompat::LegacyV1),
            daemon_version: config.daemon_version.clone(),
            session_id: session_id.clone(),
            max_frame_bytes: negotiated_max,
            ping_interval_ms: config.ping_interval_ms,
            idle_timeout_ms: config.idle_timeout_ms,
            capabilities: config.capabilities.clone(),
            snapshot: snapshot.clone(),
        };
        if let Err(err) = check_res.validate() {
            let _ = self.send_response_err(req_id, err.to_error_object());
            return Err(err);
        }

        let res_val = serde_json::json!({
            "protocol": PROTOCOL_NAME,
            "negotiated_version": 1u32,
            "daemon_version": config.daemon_version,
            "session_id": session_id,
            "max_frame_bytes": negotiated_max,
            "ping_interval_ms": config.ping_interval_ms,
            "idle_timeout_ms": config.idle_timeout_ms,
            "capabilities": config.capabilities,
            "snapshot": snapshot,
        });
        let Value::Object(res_map) = res_val else {
            return Err(CtlError::InvalidFrame(
                "legacy hello result did not serialize to object".into(),
            ));
        };

        self.send_response_ok(req_id, res_map)?;
        self.max_frame_bytes = (negotiated_max as usize).min(MAX_FRAME_BYTES);
        self.peer_protocol_version = Some(LEGACY_V1_VERSION_STR.to_owned());
        self.negotiated_protocol_version = Some(LEGACY_V1_VERSION_STR.to_owned());
        self.protocol_compat = ProtocolCompat::LegacyV1;
        self.handshaken = true;
        Ok(synthesized)
    }

    /// Reads the next envelope (rejecting calls before `accept_hello` succeeds).
    pub fn recv_envelope(&mut self) -> Result<Envelope, CtlError> {
        if !self.handshaken {
            return Err(CtlError::HandshakeRequired);
        }
        read_frame(&mut self.stream, self.max_frame_bytes)
    }

    /// Sends a daemon-initiated request using the next even `id`.
    pub fn send_request(
        &mut self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<u64, CtlError> {
        let id = self.next_request_id();
        let env = Envelope::Req {
            id,
            method: method.to_owned(),
            params,
        };
        write_frame(&mut self.stream, &env, self.max_frame_bytes)?;
        Ok(id)
    }

    /// Sends a successful response (`"ok": true`) correlated by `id`.
    pub fn send_response_ok(
        &mut self,
        id: u64,
        result: Map<String, Value>,
    ) -> Result<(), CtlError> {
        write_frame(
            &mut self.stream,
            &Envelope::ResOk { id, result },
            self.max_frame_bytes,
        )
    }

    /// Sends a failed response (`"ok": false`) correlated by `id`.
    pub fn send_response_err(&mut self, id: u64, error: ErrorObject) -> Result<(), CtlError> {
        write_frame(
            &mut self.stream,
            &Envelope::ResErr { id, error },
            self.max_frame_bytes,
        )
    }

    /// Sends a one-way `notify` push frame.
    pub fn send_notify(
        &mut self,
        method: &str,
        seq: Option<u64>,
        ts_ms: Option<u64>,
        params: Map<String, Value>,
    ) -> Result<(), CtlError> {
        write_frame(
            &mut self.stream,
            &Envelope::Notify {
                method: method.to_owned(),
                seq,
                ts_ms,
                params,
            },
            self.max_frame_bytes,
        )
    }

    /// Sends a `ping` frame.
    pub fn send_ping(&mut self, ts_ms: u64) -> Result<(), CtlError> {
        write_frame(&mut self.stream, &Envelope::Ping { ts_ms }, self.max_frame_bytes)
    }

    /// Sends a `pong` frame.
    pub fn send_pong(&mut self, ts_ms: u64) -> Result<(), CtlError> {
        write_frame(&mut self.stream, &Envelope::Pong { ts_ms }, self.max_frame_bytes)
    }
}
