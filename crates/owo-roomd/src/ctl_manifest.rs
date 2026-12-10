//! `owo-ctl` `AbilityManifest` declaration for `room.*` capabilities and metadata-only
//! outbound event enforcement (`<= 4 KiB`, zero raw media/PII/secrets).

use std::path::Path;

use owo_ctl::{
    AbilityManifest, CommandSpec, CtlError, EventSpec, MAX_EVENT_PAYLOAD_BYTES, MAX_SUN_PATH_BYTES,
    RegisterParams, RiskTier, SurfaceSpec, is_valid_event_topic,
};
use owo_room_core::{SERVICE_ID, version};
use serde_json::{Map, Value, json};

/// Maximum serialized byte size of an outbound `room.*` metadata event (`4 KiB`).
pub const MAX_METADATA_EVENT_BYTES: usize = MAX_EVENT_PAYLOAD_BYTES;

/// Canonical `owo-ctl` event topic for room session lifecycle transitions.
pub const ROOM_SESSION_STATE_TOPIC: &str = "room.session.state";

/// Canonical `owo-ctl` event topic for knocking-room queue changes.
pub const ROOM_KNOCK_CHANGED_TOPIC: &str = "room.knock.changed";

/// Canonical `owo-ctl` event topic for `OwO Speak` visible `REC` broadcast transitions.
pub const ROOM_REC_CHANGED_TOPIC: &str = "room.rec.changed";

/// Capabilities advertised by `libexec/owo-roomd` in `hello` and `register`.
pub const ROOM_CAPABILITIES: &[&str] = &[
    "abilities.register",
    "command.invoke",
    "health.report",
    "state.publish",
    "state.watch",
    "event.emit",
    "event.subscribe",
    "config.changed",
    "update.lifecycle",
];

/// Forbidden field names (case-insensitive substring match) that indicate raw media,
/// terminal payloads, credentials, or PII leaking onto the metadata-only control plane.
const FORBIDDEN_EVENT_KEYS: &[&str] = &[
    "sdp",
    "ice_candidate",
    "audio",
    "video",
    "pcm",
    "jpeg",
    "png",
    "frame_bytes",
    "pty_data",
    "secret",
    "password",
    "token",
    "credential",
    "private_key",
    "authorization",
    "join_secret",
    "email",
    "phone",
    "ssn",
    "ip_address",
];

/// Builds the full `owo-ctl` [`RegisterParams`] for `libexec/owo-roomd`.
#[must_use]
pub fn build_register_params(direct_socket_path: Option<&Path>) -> RegisterParams {
    let direct_socket_path = direct_socket_path
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s.len() <= MAX_SUN_PATH_BYTES);

    RegisterParams {
        service_id: SERVICE_ID.to_owned(),
        version: version().to_owned(),
        pid: std::process::id(),
        direct_socket_path,
        capabilities: ROOM_CAPABILITIES
            .iter()
            .map(|cap| (*cap).to_owned())
            .collect(),
        abilities: build_ability_manifest(),
    }
}

/// Builds the canonical `AbilityManifest` (`commands[]`, `events[]`, `surfaces[]`) for `room`.
#[must_use]
pub fn build_ability_manifest() -> AbilityManifest {
    let empty_obj = value_to_object(json!({
        "type": "object",
        "properties": {},
        "required": [],
        "additionalProperties": false
    }));
    let generic_obj = value_to_object(json!({ "type": "object" }));
    let knock_id_schema = value_to_object(json!({
        "type": "object",
        "properties": {
            "knock_id": { "type": "string", "minLength": 1, "maxLength": 128 }
        },
        "required": ["knock_id"],
        "additionalProperties": false
    }));
    let peer_id_schema = value_to_object(json!({
        "type": "object",
        "properties": {
            "peer_id": { "type": "string", "minLength": 1, "maxLength": 128 }
        },
        "required": ["peer_id"],
        "additionalProperties": false
    }));
    let pane_id_schema = value_to_object(json!({
        "type": "object",
        "properties": {
            "pane_id": { "type": "string", "minLength": 1, "maxLength": 128 }
        },
        "required": ["pane_id"],
        "additionalProperties": false
    }));
    let grant_input_schema = value_to_object(json!({
        "type": "object",
        "properties": {
            "pane_id": { "type": "string", "minLength": 1, "maxLength": 128 },
            "peer_id": { "type": "string", "minLength": 1, "maxLength": 128 }
        },
        "required": ["pane_id", "peer_id"],
        "additionalProperties": false
    }));

    let commands = vec![
        // Lifecycle & read-only commands
        cmd(
            "room.version",
            "Return owo-roomd version and protocol compatibility metadata.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.health",
            "Return owo-roomd health and active call status.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.status",
            "Inspect daemon state, active session status, ingress mode, idle timer, and OwO Speak REC broadcast state.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.list_peers",
            "List admitted peers, media/screen-share flags, and terminal co-working permissions.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.list_knocks",
            "List pending knocking-room requests with display names, timestamps, and remaining TTL.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.get_join_link",
            "Return the active session universal join link when a session is running.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        cmd(
            "room.coworking_status",
            "Inspect Phase 3 shared panes, mode, and active remote input grants.",
            &empty_obj,
            &generic_obj,
            RiskTier::ReadOnly,
            false,
            true,
        ),
        // Privileged session & co-working commands
        cmd(
            "room.start",
            "Start a user-initiated room session and bind the ephemeral guest HTTPS/WSS plane.",
            &generic_obj,
            &generic_obj,
            RiskTier::Privileged,
            false,
            false,
        ),
        cmd(
            "room.admit_peer",
            "Admit a knocking guest into the active room.",
            &knock_id_schema,
            &generic_obj,
            RiskTier::Privileged,
            false,
            false,
        ),
        cmd(
            "room.share_terminal",
            "Share an OwO Mux pane in Phase 3 read-only co-working.",
            &pane_id_schema,
            &generic_obj,
            RiskTier::Privileged,
            false,
            false,
        ),
        cmd(
            "room.grant_terminal_input",
            "Grant revocable remote PTY input on an already-shared pane.",
            &grant_input_schema,
            &generic_obj,
            RiskTier::Privileged,
            false,
            false,
        ),
        // Config write & immediate kill-switches
        cmd(
            "room.config_write",
            "Update ~/.config/owo/room.toml (forbids plaintext TURN secrets).",
            &generic_obj,
            &generic_obj,
            RiskTier::Write,
            false,
            false,
        ),
        cmd(
            "room.stop",
            "Kill-switch: immediately terminate the active room and restore zero idle ports.",
            &empty_obj,
            &generic_obj,
            RiskTier::Write,
            false,
            true,
        ),
        cmd(
            "room.kick_peer",
            "Kill-switch: immediately disconnect a peer and revoke any co-working grants.",
            &peer_id_schema,
            &generic_obj,
            RiskTier::Write,
            false,
            false,
        ),
        cmd(
            "room.reject_knock",
            "Kill-switch: immediately reject and evict a pending knock from the lobby queue.",
            &knock_id_schema,
            &generic_obj,
            RiskTier::Write,
            false,
            false,
        ),
        cmd(
            "room.revoke_terminal_share",
            "Kill-switch: immediately stop streaming a shared terminal pane and revoke remote input grants.",
            &pane_id_schema,
            &generic_obj,
            RiskTier::Write,
            false,
            true,
        ),
        cmd(
            "room.mute_local",
            "Kill-switch: immediately mute local microphone/camera/screen-share tracks fail-closed.",
            &empty_obj,
            &generic_obj,
            RiskTier::Write,
            false,
            true,
        ),
    ];

    let events = vec![
        EventSpec {
            topic: ROOM_SESSION_STATE_TOPIC.to_owned(),
            description: "Metadata-only room session lifecycle transitions (<= 4 KiB; zero media, SDP, or secrets).".to_owned(),
            payload_schema: Some(value_to_object(json!({
                "type": "object",
                "properties": {
                    "room_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "state": { "type": "string", "enum": ["idle", "starting", "active", "stopping"] },
                    "peer_count": { "type": "integer", "minimum": 0, "maximum": 16 },
                    "ts_unix_ms": { "type": "integer", "minimum": 0 }
                },
                "required": ["state"],
                "additionalProperties": false
            }))),
        },
        EventSpec {
            topic: ROOM_KNOCK_CHANGED_TOPIC.to_owned(),
            description: "Metadata-only knocking-room queue updates (<= 4 KiB; zero PII or secrets).".to_owned(),
            payload_schema: Some(value_to_object(json!({
                "type": "object",
                "properties": {
                    "knock_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "status": { "type": "string", "enum": ["pending", "admitted", "rejected", "expired"] },
                    "pending_count": { "type": "integer", "minimum": 0 },
                    "ts_unix_ms": { "type": "integer", "minimum": 0 }
                },
                "required": ["knock_id", "status"],
                "additionalProperties": false
            }))),
        },
        EventSpec {
            topic: ROOM_REC_CHANGED_TOPIC.to_owned(),
            description: "Metadata-only OwO Speak visible REC broadcast state changes (<= 4 KiB).".to_owned(),
            payload_schema: Some(value_to_object(json!({
                "type": "object",
                "properties": {
                    "recording": { "type": "boolean" },
                    "visible_indicator": { "type": "boolean", "const": true },
                    "ts_unix_ms": { "type": "integer", "minimum": 0 }
                },
                "required": ["recording", "visible_indicator"],
                "additionalProperties": false
            }))),
        },
    ];

    let surfaces = vec![SurfaceSpec {
        surface: SERVICE_ID.to_owned(),
        path: None,
        title: "OwO Room".to_owned(),
        description:
            "Local host control plane for direct P2P voice, video, screen-share, knocking room, and Phase 3 terminal co-working."
                .to_owned(),
        route_params: Vec::new(),
    }];

    AbilityManifest {
        commands,
        events,
        surfaces,
    }
}

/// Validates an outbound `room.*` event payload against metadata-only rules and the `4 KiB` cap.
///
/// Rejects:
/// - invalid or non-`room.` event topics,
/// - any nested key matching raw media, PTY, credential, or PII indicators,
/// - serialized JSON payloads exceeding [`MAX_METADATA_EVENT_BYTES`] (`4_096` bytes).
pub fn validate_metadata_event(topic: &str, payload: &Map<String, Value>) -> Result<(), CtlError> {
    if !is_valid_event_topic(topic) || !topic.starts_with("room.") {
        return Err(CtlError::InvalidParams(format!(
            "invalid room event topic '{topic}' (must start with 'room.')"
        )));
    }

    scan_metadata_only_map(payload)?;

    let encoded = serde_json::to_vec(payload)
        .map_err(|err| CtlError::InvalidFrame(format!("serialize room event: {err}")))?;
    if encoded.len() > MAX_METADATA_EVENT_BYTES {
        return Err(CtlError::FrameTooLarge {
            len: encoded.len(),
            max: MAX_METADATA_EVENT_BYTES,
        });
    }

    Ok(())
}

/// Validates and serializes a metadata-only `room.*` event payload to compact JSON bytes.
pub fn serialize_metadata_event(
    topic: &str,
    payload: &Map<String, Value>,
) -> Result<Vec<u8>, CtlError> {
    validate_metadata_event(topic, payload)?;
    serde_json::to_vec(payload)
        .map_err(|err| CtlError::InvalidFrame(format!("serialize room event: {err}")))
}

fn scan_metadata_only_map(map: &Map<String, Value>) -> Result<(), CtlError> {
    for (key, value) in map {
        let lower = key.to_ascii_lowercase();
        if FORBIDDEN_EVENT_KEYS
            .iter()
            .any(|forbidden| lower.contains(forbidden))
        {
            return Err(CtlError::InvalidParams(format!(
                "forbidden raw media/PII/secret key '{key}' in metadata-only event payload"
            )));
        }
        scan_metadata_only_value(value)?;
    }
    Ok(())
}

fn scan_metadata_only_value(value: &Value) -> Result<(), CtlError> {
    match value {
        Value::Object(map) => scan_metadata_only_map(map),
        Value::Array(items) => {
            for item in items {
                scan_metadata_only_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn cmd(
    name: &str,
    description: &str,
    input_schema: &Map<String, Value>,
    output_schema: &Map<String, Value>,
    risk_tier: RiskTier,
    requires_approval: bool,
    idempotent: bool,
) -> CommandSpec {
    CommandSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: input_schema.clone(),
        output_schema: output_schema.clone(),
        risk_tier,
        requires_approval,
        async_job: false,
        idempotent,
        deprecated: false,
        since_version: None,
    }
}

fn value_to_object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn ability_manifest_and_register_params_validate_cleanly() -> Result<(), CtlError> {
        let manifest = build_ability_manifest();
        manifest.validate()?;
        assert!(manifest.commands.len() >= 15);
        assert!(
            manifest
                .commands
                .iter()
                .all(|c| c.name.starts_with("room."))
        );
        assert!(manifest.events.iter().all(|e| e.topic.starts_with("room.")));
        assert_eq!(manifest.surfaces.len(), 1);
        assert_eq!(manifest.surfaces[0].surface, "room");

        let sock = PathBuf::from("/opt/owo/room/control.sock");
        let params = build_register_params(Some(&sock));
        params.validate()?;
        assert_eq!(params.service_id, "room");
        assert_eq!(
            params.direct_socket_path.as_deref(),
            Some("/opt/owo/room/control.sock")
        );
        Ok(())
    }

    #[test]
    fn metadata_event_accepts_valid_payload_within_4kib() -> Result<(), CtlError> {
        let payload = value_to_object(json!({
            "room_id": "rm_01",
            "state": "active",
            "peer_count": 3,
            "ts_unix_ms": 1_700_000_000_000u64
        }));
        let bytes = serialize_metadata_event(ROOM_SESSION_STATE_TOPIC, &payload)?;
        assert!(bytes.len() <= MAX_METADATA_EVENT_BYTES);
        Ok(())
    }

    #[test]
    fn metadata_event_rejects_oversized_payload_over_4kib() {
        let big = "a".repeat(MAX_METADATA_EVENT_BYTES + 1);
        let payload = value_to_object(json!({
            "state": "active",
            "note": big
        }));
        let err = serialize_metadata_event(ROOM_SESSION_STATE_TOPIC, &payload);
        assert!(matches!(err, Err(CtlError::FrameTooLarge { .. })));
    }

    #[test]
    fn metadata_event_rejects_raw_media_pii_and_secret_keys() {
        for forbidden_key in [
            "sdp",
            "audio_chunk",
            "pty_data",
            "join_secret",
            "user_email",
        ] {
            let mut nested = Map::new();
            nested.insert(
                forbidden_key.to_owned(),
                Value::String("redacted".to_owned()),
            );
            let mut root = Map::new();
            root.insert("state".to_owned(), Value::String("active".to_owned()));
            root.insert("details".to_owned(), Value::Object(nested));

            let err = validate_metadata_event(ROOM_SESSION_STATE_TOPIC, &root);
            assert!(
                matches!(err, Err(CtlError::InvalidParams(_))),
                "expected key '{forbidden_key}' to be rejected"
            );
        }

        let valid = value_to_object(json!({ "state": "idle" }));
        assert!(matches!(
            validate_metadata_event("speak.runtime", &valid),
            Err(CtlError::InvalidParams(_))
        ));
    }
}
