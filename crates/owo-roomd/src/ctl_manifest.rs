//! `owo-ctl` `AbilityManifest` declaration for `room.*` capabilities and metadata-only
//! outbound event enforcement (`<= 4 KiB`, zero raw media/PII/secrets).

use std::path::Path;

use owo_ctl::{
    AbilityManifest, CAPABILITY_LIFECYCLE, CommandSpec, CtlError, EventSpec,
    MAX_EVENT_PAYLOAD_BYTES, MAX_SUN_PATH_BYTES, RegisterParams, SurfaceSpec, is_valid_event_topic,
};
use owo_room_core::{SERVICE_ID, version};
use serde_json::{Map, Value, json};

use crate::parity::PARITY_TOOLS;
use crate::policy::RoomPolicy;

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
    CAPABILITY_LIFECYCLE,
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

/// Builds the canonical `AbilityManifest` (`commands[]`, `events[]`, `surfaces[]`) for `room`
/// directly from [`PARITY_TOOLS`] (single source of truth; zero drift), computing
/// `requires_approval` dynamically from the effective `mcp-policy.toml` (defaulting to `false`
/// under absent / `allow` policy).
#[must_use]
pub fn build_ability_manifest() -> AbilityManifest {
    build_ability_manifest_with_policy(&RoomPolicy::load_effective_default())
}

/// Builds the canonical `AbilityManifest` with `requires_approval` computed dynamically from
/// `policy` (`false` under default-open `allow`; `true` only when opted into `prompt-user`).
#[must_use]
pub fn build_ability_manifest_with_policy(policy: &RoomPolicy) -> AbilityManifest {
    let generic_obj = value_to_object(json!({ "type": "object" }));
    let commands: Vec<CommandSpec> = PARITY_TOOLS
        .iter()
        .map(|tool| CommandSpec {
            name: tool.ctl_command.to_owned(),
            description: tool.description.to_owned(),
            input_schema: tool.input_schema(),
            output_schema: generic_obj.clone(),
            risk_tier: tool.tier.risk_tier(),
            requires_approval: policy.requires_approval_for_action(tool.action),
            async_job: false,
            idempotent: tool.idempotent,
            deprecated: false,
            since_version: None,
        })
        .collect();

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
    serialize_metadata_event(topic, payload).map(|_| ())
}

/// Validates and serializes a metadata-only `room.*` event payload to compact JSON bytes.
pub fn serialize_metadata_event(
    topic: &str,
    payload: &Map<String, Value>,
) -> Result<Vec<u8>, CtlError> {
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

    Ok(encoded)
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
    fn ability_manifest_computes_requires_approval_dynamically_from_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        // Default-open Allow: zero actions require approval.
        let allow_manifest = build_ability_manifest_with_policy(&RoomPolicy::standard_loaded());
        assert!(
            allow_manifest.commands.iter().all(|c| !c.requires_approval),
            "under default Allow policy, requires_approval must be false for all commands"
        );

        // Opt-in PromptUser: mutating + speak_meeting_* require approval; ReadOnly + kill-switches do not.
        let prompt_policy = RoomPolicy::parse_toml(
            "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
        )?;
        let prompt_manifest = build_ability_manifest_with_policy(&prompt_policy);
        for cmd in &prompt_manifest.commands {
            let expected = matches!(
                cmd.name.as_str(),
                "room.start_room"
                    | "room.admit_peer"
                    | "room.share_terminal"
                    | "room.config_write"
                    | "room.speak_meeting_start"
                    | "room.speak_meeting_stop"
            );
            assert_eq!(
                cmd.requires_approval, expected,
                "unexpected requires_approval for {} under prompt-user",
                cmd.name
            );
        }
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
