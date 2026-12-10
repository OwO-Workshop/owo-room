//! Single authoritative `PARITY_TOOLS` table mapping every OwO Room action 1:1 across:
//! - CLI (`owo room <action>`) via `bin/owo` (`owo-control/one_cli.rs`),
//! - Control plane (`owo-ctl/v1` `room.<action>`) via `owod` + `room/control.sock`, and
//! - MCP (`owo_room_<action>`) via `owo mcp --service room` (`owo-control/mcp.rs`).
//!
//! Zero drift: `ctl_manifest.rs` (`AbilityManifest`) and `control_rpc.rs` (`service/describe` +
//! `ctl/call`) both derive directly from [`PARITY_TOOLS`].

use crate::policy::ServicePolicyTier;
use owo_ctl::RiskTier;
use owo_room_core::token::validate_https_origin;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

/// Policy and Pillar 5 approval tier for each tool in [`PARITY_TOOLS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParityTier {
    /// Default-allowed read-only inspection action (no approval card required).
    ReadOnly,
    /// Privileged or state-mutating action (allowed directly under default-open `allow`;
    /// gated by a Pillar 5 Micro-Approval Card when opted into `prompt-user`).
    PromptUser,
    /// Emergency safety kill-switch: executes immediately without waiting for approval cards,
    /// even under restricted policy states.
    AllowSafety,
}

impl ParityTier {
    /// Maps this parity tier to the `owo-ctl` [`RiskTier`] published in `AbilityManifest`.
    #[must_use]
    pub const fn risk_tier(self) -> RiskTier {
        match self {
            Self::ReadOnly => RiskTier::ReadOnly,
            Self::PromptUser => RiskTier::Privileged,
            Self::AllowSafety => RiskTier::Write,
        }
    }

    /// Returns `true` for read-only inspection actions.
    #[must_use]
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly)
    }

    /// Returns `true` when this tier requires a Pillar 5 Micro-Approval Card under the
    /// effective [`ServicePolicyTier`] (`false` under default-open `Allow`; `true` only when
    /// opted into `PromptUser`).
    #[must_use]
    pub const fn requires_approval(self, effective_tier: ServicePolicyTier) -> bool {
        matches!(
            (self, effective_tier),
            (Self::PromptUser, ServicePolicyTier::PromptUser)
        )
    }

    /// Returns `true` for emergency safety kill-switches (`AllowSafety`).
    #[must_use]
    pub const fn is_safety_kill_switch(self) -> bool {
        matches!(self, Self::AllowSafety)
    }
}

/// CLI flag specification exposed for `start_room` ingress options and other parameterized tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliFlagSpec {
    /// Canonical CLI flag (e.g. `"--private"`, `"--lan"`, `"--url"`).
    pub flag: &'static str,
    /// Corresponding JSON argument key (e.g. `"private"`, `"lan"`, `"url"`).
    pub param: &'static str,
    /// Whether the flag takes a string value (`true`) or is a boolean switch (`false`).
    pub takes_value: bool,
    /// Plain-English description of the flag.
    pub description: &'static str,
}

/// Ingress CLI flags for `start_room` (`--private`, `--lan`, `--url`).
pub const START_ROOM_INGRESS_FLAGS: &[CliFlagSpec] = &[
    CliFlagSpec {
        flag: "--private",
        param: "private",
        takes_value: false,
        description: "Expose room privately on the host's tailnet via Tailscale Serve (zero public internet exposure).",
    },
    CliFlagSpec {
        flag: "--lan",
        param: "lan",
        takes_value: false,
        description: "Expose room only on the local RFC 1918 LAN with ephemeral TLS.",
    },
    CliFlagSpec {
        flag: "--url",
        param: "url",
        takes_value: true,
        description: "Expose room behind an explicit user-configured https:// reverse-proxy origin.",
    },
];

/// Authoritative 1:1 definition of a single OwO Room action across CLI, `owo-ctl/v1`, and MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityTool {
    /// Canonical action identifier (e.g. `"start_room"`).
    pub action: &'static str,
    /// CLI subcommand under `owo room <cli_subcommand>`.
    pub cli_subcommand: &'static str,
    /// Control-plane `owo-ctl/v1` command name (`room.<action>`).
    pub ctl_command: &'static str,
    /// Canonical MCP wire tool name (`owo_room_<action>`).
    pub mcp_tool: &'static str,
    /// Tier classification (`ReadOnly`, `PromptUser`, `AllowSafety`).
    pub tier: ParityTier,
    /// Human-readable description shared across CLI help, `AbilityManifest`, and MCP.
    pub description: &'static str,
    /// Whether repeated invocations are idempotent.
    pub idempotent: bool,
    /// Explicit CLI flags accepted by this action (e.g. `start_room` ingress flags).
    pub cli_flags: &'static [CliFlagSpec],
}

impl ParityTool {
    /// Builds the JSON Schema (`inputSchema`) advertised in `AbilityManifest` and `service/describe`.
    #[must_use]
    pub fn input_schema(&self) -> Map<String, Value> {
        let val = match self.action {
            "status"
            | "health"
            | "version"
            | "list_peers"
            | "get_room_info"
            | "get_recording_state"
            | "list_shared_terminals"
            | "list_approvals"
            | "stop_room" => json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }),
            "speak_meeting_start" | "speak_meeting_stop" => json!({
                "type": "object",
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "pattern": "^apr_[0-9a-f]{32}$"
                    },
                    "approval_token": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$"
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
            "get_approval" => json!({
                "type": "object",
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "minLength": 36,
                        "maxLength": 36,
                        "pattern": "^apr_[0-9a-f]{32}$"
                    }
                },
                "required": ["approval_id"],
                "additionalProperties": false
            }),
            "start_room" => json!({
                "type": "object",
                "properties": {
                    "private": {
                        "type": "boolean",
                        "description": "CLI --private: Tailscale Serve (tailnet-only, zero public internet exposure)."
                    },
                    "lan": {
                        "type": "boolean",
                        "description": "CLI --lan: Local RFC 1918 LAN only."
                    },
                    "url": {
                        "type": "string",
                        "minLength": 9,
                        "maxLength": 2048,
                        "pattern": "^https://",
                        "description": "CLI --url <https://...>: Explicit user-configured HTTPS reverse-proxy origin."
                    },
                    "max_peers": {
                        "type": "integer",
                        "minimum": 2,
                        "maximum": 5
                    },
                    "approval_id": {
                        "type": "string",
                        "pattern": "^apr_[0-9a-f]{32}$"
                    },
                    "approval_token": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$"
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
            "admit_peer" => json!({
                "type": "object",
                "properties": {
                    "peer_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "knock_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "approval_id": {
                        "type": "string",
                        "pattern": "^apr_[0-9a-f]{32}$"
                    },
                    "approval_token": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$"
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
            "share_terminal" => json!({
                "type": "object",
                "properties": {
                    "pane_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "peer_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "peer_label": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "mode": { "type": "string", "enum": ["watch", "drive"], "default": "watch" },
                    "ttl_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "default": 300 },
                    "read_only": { "type": "boolean", "default": true },
                    "approval_id": {
                        "type": "string",
                        "pattern": "^apr_[0-9a-f]{32}$"
                    },
                    "approval_token": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$"
                    }
                },
                "required": ["pane_id"],
                "additionalProperties": false
            }),
            "config_write" => json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "value": {},
                    "approval_id": {
                        "type": "string",
                        "pattern": "^apr_[0-9a-f]{32}$"
                    },
                    "approval_token": {
                        "type": "string",
                        "pattern": "^[0-9a-f]{64}$"
                    }
                },
                "required": ["key", "value"],
                "additionalProperties": false
            }),
            "kick_peer" => json!({
                "type": "object",
                "properties": {
                    "peer_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["peer_id"],
                "additionalProperties": false
            }),
            "revoke_terminal_share" => json!({
                "type": "object",
                "properties": {
                    "pane_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "all": { "type": "boolean", "default": false }
                },
                "required": ["pane_id"],
                "additionalProperties": false
            }),
            _ => json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }),
        };

        match val {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

/// Single authoritative 1:1 parity table for OwO Room (`owo room <action>` <-> `room.<action>` <->
/// `owo_room_<action>`).
pub const PARITY_TOOLS: &[ParityTool] = &[
    // ReadOnly (9 actions — default allowed, zero approval prompts)
    ParityTool {
        action: "status",
        cli_subcommand: "status",
        ctl_command: "room.status",
        mcp_tool: "owo_room_status",
        tier: ParityTier::ReadOnly,
        description: "Inspect daemon state, active session status, ingress mode, idle timer, and OwO Speak REC state.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "health",
        cli_subcommand: "health",
        ctl_command: "room.health",
        mcp_tool: "owo_room_health",
        tier: ParityTier::ReadOnly,
        description: "Return owo-roomd health and active call status.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "version",
        cli_subcommand: "version",
        ctl_command: "room.version",
        mcp_tool: "owo_room_version",
        tier: ParityTier::ReadOnly,
        description: "Return owo-roomd version and protocol compatibility metadata.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "list_peers",
        cli_subcommand: "list_peers",
        ctl_command: "room.list_peers",
        mcp_tool: "owo_room_list_peers",
        tier: ParityTier::ReadOnly,
        description: "List admitted peers, media/screen-share flags, and terminal co-working permissions.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "get_room_info",
        cli_subcommand: "get_room_info",
        ctl_command: "room.get_room_info",
        mcp_tool: "owo_room_get_room_info",
        tier: ParityTier::ReadOnly,
        description: "Return active room metadata, ingress mode, peer count, and room identifier.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "get_recording_state",
        cli_subcommand: "get_recording_state",
        ctl_command: "room.get_recording_state",
        mcp_tool: "owo_room_get_recording_state",
        tier: ParityTier::ReadOnly,
        description: "Return current OwO Speak auto-REC broadcast state and mandatory visible indicator flag.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "list_shared_terminals",
        cli_subcommand: "list_shared_terminals",
        ctl_command: "room.list_shared_terminals",
        mcp_tool: "owo_room_list_shared_terminals",
        tier: ParityTier::ReadOnly,
        description: "List Phase 3 shared OwO Mux terminal panes and active remote input grants.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "list_approvals",
        cli_subcommand: "list_approvals",
        ctl_command: "room.list_approvals",
        mcp_tool: "owo_room_list_approvals",
        tier: ParityTier::ReadOnly,
        description: "List staged Pillar 5 Micro-Approval Cards (never exposes single-use tokens).",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "get_approval",
        cli_subcommand: "get_approval",
        ctl_command: "room.get_approval",
        mcp_tool: "owo_room_get_approval",
        tier: ParityTier::ReadOnly,
        description: "Inspect a single Pillar 5 Micro-Approval Card by approval_id (never exposes single-use tokens).",
        idempotent: true,
        cli_flags: &[],
    },
    // PromptUser (6 actions — allowed directly under default-open `allow`, gated under opt-in `prompt-user`)
    ParityTool {
        action: "start_room",
        cli_subcommand: "start_room",
        ctl_command: "room.start_room",
        mcp_tool: "owo_room_start_room",
        tier: ParityTier::PromptUser,
        description: "Start a user-initiated room session (--private, --lan, or --url) and bind the ephemeral guest plane.",
        idempotent: false,
        cli_flags: START_ROOM_INGRESS_FLAGS,
    },
    ParityTool {
        action: "admit_peer",
        cli_subcommand: "admit_peer",
        ctl_command: "room.admit_peer",
        mcp_tool: "owo_room_admit_peer",
        tier: ParityTier::PromptUser,
        description: "Admit a knocking guest peer into the active room after Pillar 5 approval.",
        idempotent: false,
        cli_flags: &[],
    },
    ParityTool {
        action: "share_terminal",
        cli_subcommand: "share_terminal",
        ctl_command: "room.share_terminal",
        mcp_tool: "owo_room_share_terminal",
        tier: ParityTier::PromptUser,
        description: "Share an OwO Mux terminal pane in Phase 3 read-only co-working after Pillar 5 approval.",
        idempotent: false,
        cli_flags: &[],
    },
    ParityTool {
        action: "config_write",
        cli_subcommand: "config_write",
        ctl_command: "room.config_write",
        mcp_tool: "owo_room_config_write",
        tier: ParityTier::PromptUser,
        description: "Update ~/.config/owo/room.toml after Pillar 5 approval (forbids plaintext TURN secrets).",
        idempotent: false,
        cli_flags: &[],
    },
    // AllowSafety (3 actions — instant emergency kill-switches)
    ParityTool {
        action: "stop_room",
        cli_subcommand: "stop_room",
        ctl_command: "room.stop_room",
        mcp_tool: "owo_room_stop_room",
        tier: ParityTier::AllowSafety,
        description: "Kill-switch: immediately terminate the active room, disconnect all peers, and restore zero idle ports.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "kick_peer",
        cli_subcommand: "kick_peer",
        ctl_command: "room.kick_peer",
        mcp_tool: "owo_room_kick_peer",
        tier: ParityTier::AllowSafety,
        description: "Kill-switch: immediately disconnect a peer and revoke any co-working grants.",
        idempotent: false,
        cli_flags: &[],
    },
    ParityTool {
        action: "revoke_terminal_share",
        cli_subcommand: "revoke_terminal_share",
        ctl_command: "room.revoke_terminal_share",
        mcp_tool: "owo_room_revoke_terminal_share",
        tier: ParityTier::AllowSafety,
        description: "Kill-switch: immediately stop streaming a shared terminal pane and revoke all remote input grants.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "speak_meeting_start",
        cli_subcommand: "speak_meeting_start",
        ctl_command: "room.speak_meeting_start",
        mcp_tool: "owo_room_speak_meeting_start",
        tier: ParityTier::PromptUser,
        description: "1-click bridge: start OwO Speak Meeting Mode recording via owod.sock with Pillar 1 control.sock fallback.",
        idempotent: true,
        cli_flags: &[],
    },
    ParityTool {
        action: "speak_meeting_stop",
        cli_subcommand: "speak_meeting_stop",
        ctl_command: "room.speak_meeting_stop",
        mcp_tool: "owo_room_speak_meeting_stop",
        tier: ParityTier::PromptUser,
        description: "1-click bridge: stop OwO Speak Meeting Mode recording via owod.sock with Pillar 1 control.sock fallback.",
        idempotent: true,
        cli_flags: &[],
    },
];

/// Looks up a [`ParityTool`] by canonical action name, CLI subcommand, `room.<action>`, or
/// `owo_room_<action>`.
#[must_use]
pub fn lookup_tool(name: &str) -> Option<&'static ParityTool> {
    PARITY_TOOLS.iter().find(|tool| {
        tool.action == name
            || tool.cli_subcommand == name
            || tool.ctl_command == name
            || tool.mcp_tool == name
    })
}

/// Decoded ingress mode for `start_room` from CLI flags (`--private`, `--lan`, `--url`) or JSON
/// arguments (`private`, `lan`, `url` / `public_url`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum StartRoomIngress {
    /// Default Tailscale Funnel mode (no `--private`, `--lan`, or `--url` specified).
    Funnel,
    /// `--private`: Tailscale Serve (tailnet-only).
    Private,
    /// `--lan`: Local RFC 1918 LAN only.
    Lan,
    /// `--url <https://...>`: Explicit validated HTTPS custom origin.
    CustomUrl { public_url: String },
}

/// Fail-closed validation errors when decoding `start_room` ingress flags/arguments.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StartRoomIngressError {
    /// Multiple mutually exclusive ingress modes were requested simultaneously.
    #[error(
        "conflicting start_room ingress flags: specify at most one of --private, --lan, or --url"
    )]
    ConflictingFlags,

    /// An ingress flag had an invalid JSON type.
    #[error("invalid type for start_room parameter '{field}'")]
    InvalidParamType { field: &'static str },

    /// Custom `--url` failed fail-closed `https://` origin validation.
    #[error("invalid --url value: {reason}")]
    InvalidCustomUrl { reason: String },
}

/// Parses and validates `start_room` ingress arguments (`private`, `lan`, `url` / `public_url`,
/// or raw `--private` / `--lan` / `--url` flag keys).
pub fn parse_start_room_ingress(
    params: &Map<String, Value>,
) -> Result<StartRoomIngress, StartRoomIngressError> {
    let private = read_opt_bool(params, "private")? || read_opt_bool(params, "--private")?;
    let lan = read_opt_bool(params, "lan")? || read_opt_bool(params, "--lan")?;

    let raw_url = match (
        read_opt_string(params, "url")?,
        read_opt_string(params, "--url")?,
        read_opt_string(params, "public_url")?,
    ) {
        (Some(u), None, None) | (None, Some(u), None) | (None, None, Some(u)) => Some(u),
        (None, None, None) => None,
        _ => return Err(StartRoomIngressError::ConflictingFlags),
    };

    let selected = usize::from(private) + usize::from(lan) + usize::from(raw_url.is_some());
    if selected > 1 {
        return Err(StartRoomIngressError::ConflictingFlags);
    }

    if private {
        return Ok(StartRoomIngress::Private);
    }
    if lan {
        return Ok(StartRoomIngress::Lan);
    }
    if let Some(url) = raw_url {
        validate_https_origin(&url).map_err(|err| StartRoomIngressError::InvalidCustomUrl {
            reason: err.to_string(),
        })?;
        return Ok(StartRoomIngress::CustomUrl {
            public_url: url.trim().to_owned(),
        });
    }
    Ok(StartRoomIngress::Funnel)
}

fn read_opt_bool(
    params: &Map<String, Value>,
    field: &'static str,
) -> Result<bool, StartRoomIngressError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(StartRoomIngressError::InvalidParamType { field }),
    }
}

fn read_opt_string(
    params: &Map<String, Value>,
    field: &'static str,
) -> Result<Option<String>, StartRoomIngressError> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(StartRoomIngressError::InvalidParamType { field }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn parity_tools_bijection_and_exact_tier_membership() {
        let mut actions = HashSet::new();
        let mut cli_names = HashSet::new();
        let mut ctl_names = HashSet::new();
        let mut mcp_names = HashSet::new();

        for tool in PARITY_TOOLS {
            assert!(
                actions.insert(tool.action),
                "duplicate action: {}",
                tool.action
            );
            assert!(
                cli_names.insert(tool.cli_subcommand),
                "duplicate cli_subcommand: {}",
                tool.cli_subcommand
            );
            assert!(
                ctl_names.insert(tool.ctl_command),
                "duplicate ctl_command: {}",
                tool.ctl_command
            );
            assert!(
                mcp_names.insert(tool.mcp_tool),
                "duplicate mcp_tool: {}",
                tool.mcp_tool
            );

            // Strict 1:1 naming convention across all 3 surfaces.
            assert_eq!(tool.cli_subcommand, tool.action);
            assert_eq!(tool.ctl_command, format!("room.{}", tool.action));
            assert_eq!(tool.mcp_tool, format!("owo_room_{}", tool.action));

            // Lookup resolves identically from every surface name.
            assert_eq!(lookup_tool(tool.action), Some(tool));
            assert_eq!(lookup_tool(tool.cli_subcommand), Some(tool));
            assert_eq!(lookup_tool(tool.ctl_command), Some(tool));
            assert_eq!(lookup_tool(tool.mcp_tool), Some(tool));
        }

        let read_only: HashSet<&str> = PARITY_TOOLS
            .iter()
            .filter(|t| t.tier == ParityTier::ReadOnly)
            .map(|t| t.action)
            .collect();
        let expected_read_only: HashSet<&str> = [
            "status",
            "health",
            "version",
            "list_peers",
            "get_room_info",
            "get_recording_state",
            "list_shared_terminals",
            "list_approvals",
            "get_approval",
        ]
        .into_iter()
        .collect();
        assert_eq!(read_only, expected_read_only);

        let prompt_user: HashSet<&str> = PARITY_TOOLS
            .iter()
            .filter(|t| t.tier == ParityTier::PromptUser)
            .map(|t| t.action)
            .collect();
        let expected_prompt_user: HashSet<&str> = [
            "start_room",
            "admit_peer",
            "share_terminal",
            "config_write",
            "speak_meeting_start",
            "speak_meeting_stop",
        ]
        .into_iter()
        .collect();
        assert_eq!(prompt_user, expected_prompt_user);

        let allow_safety: HashSet<&str> = PARITY_TOOLS
            .iter()
            .filter(|t| t.tier == ParityTier::AllowSafety)
            .map(|t| t.action)
            .collect();
        let expected_allow_safety: HashSet<&str> =
            ["stop_room", "kick_peer", "revoke_terminal_share"]
                .into_iter()
                .collect();
        assert_eq!(allow_safety, expected_allow_safety);

        assert_eq!(PARITY_TOOLS.len(), 18);
    }

    #[test]
    fn requires_approval_is_dynamic_by_effective_policy_tier() {
        assert!(!ParityTier::PromptUser.requires_approval(ServicePolicyTier::Allow));
        assert!(ParityTier::PromptUser.requires_approval(ServicePolicyTier::PromptUser));
        assert!(!ParityTier::PromptUser.requires_approval(ServicePolicyTier::ReadOnly));
        assert!(!ParityTier::PromptUser.requires_approval(ServicePolicyTier::Deny));

        assert!(!ParityTier::ReadOnly.requires_approval(ServicePolicyTier::Allow));
        assert!(!ParityTier::ReadOnly.requires_approval(ServicePolicyTier::PromptUser));
        assert!(!ParityTier::AllowSafety.requires_approval(ServicePolicyTier::Allow));
        assert!(!ParityTier::AllowSafety.requires_approval(ServicePolicyTier::PromptUser));
    }

    #[test]
    fn start_room_exposes_and_validates_private_lan_and_url_ingress_flags()
    -> Result<(), StartRoomIngressError> {
        let start = lookup_tool("start_room");
        assert!(start.is_some());
        if let Some(tool) = start {
            let flags: Vec<&str> = tool.cli_flags.iter().map(|f| f.flag).collect();
            assert_eq!(flags, vec!["--private", "--lan", "--url"]);
            let schema = tool.input_schema();
            let props = schema.get("properties").and_then(Value::as_object);
            assert!(props.is_some_and(|p| {
                p.contains_key("private") && p.contains_key("lan") && p.contains_key("url")
            }));
        }

        // Default funnel
        assert_eq!(
            parse_start_room_ingress(&Map::new())?,
            StartRoomIngress::Funnel
        );

        // --private
        let mut p = Map::new();
        p.insert("private".to_owned(), Value::Bool(true));
        assert_eq!(parse_start_room_ingress(&p)?, StartRoomIngress::Private);

        // --lan
        let mut l = Map::new();
        l.insert("lan".to_owned(), Value::Bool(true));
        assert_eq!(parse_start_room_ingress(&l)?, StartRoomIngress::Lan);

        // --url
        let mut u = Map::new();
        u.insert(
            "url".to_owned(),
            Value::String("https://room.example.com".to_owned()),
        );
        assert_eq!(
            parse_start_room_ingress(&u)?,
            StartRoomIngress::CustomUrl {
                public_url: "https://room.example.com".to_owned()
            }
        );

        // Conflicting flags fail closed
        let mut both = Map::new();
        both.insert("private".to_owned(), Value::Bool(true));
        both.insert("lan".to_owned(), Value::Bool(true));
        assert_eq!(
            parse_start_room_ingress(&both),
            Err(StartRoomIngressError::ConflictingFlags)
        );

        // Non-https:// URL fails closed
        let mut bad_url = Map::new();
        bad_url.insert(
            "url".to_owned(),
            Value::String("http://insecure.example.com".to_owned()),
        );
        assert!(matches!(
            parse_start_room_ingress(&bad_url),
            Err(StartRoomIngressError::InvalidCustomUrl { .. })
        ));
        Ok(())
    }
}
