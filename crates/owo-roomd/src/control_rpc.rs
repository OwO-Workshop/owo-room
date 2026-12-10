//! `Service RPC v1` (`service/describe` + `ctl/call` / `tools/call`) and `owo-ctl/v1`
//! `command.invoke` dispatcher driven by [`crate::parity::PARITY_TOOLS`], enforcing
//! [`crate::policy::RoomPolicy`] and `#5`'s unified [`AdmitApprovalStore`].

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use owo_ctl::{
    CommandInvokeParams, CommandInvokeResult, ErrorCode, ErrorObject, PROTOCOL_VERSION,
    PeerAuthPolicy,
};
use owo_room_core::approval::{
    AdmitApprovalStore, ApprovalCard, ApprovalCardMetadata, ApprovalCardState, ApprovalError,
    ApprovalId, ApprovalToken, canonicalize_json,
};
use owo_room_core::lifecycle::{MAX_ROOM_PEERS, MIN_ROOM_PEERS, validate_max_peers};
use owo_room_core::peer::sanitize_user_agent;
use owo_room_core::token::RoomId;
use owo_room_core::{
    ALLOW_UNAPPROVED_REMOTE_INPUT, REQUIRE_KNOCKING_ROOM, REQUIRE_VISIBLE_REC_INDICATOR,
    SERVICE_ID, ZERO_CLOUD_RELAY, ZERO_IDLE_PORTS, version,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::ctl_client::to_map as ctl_to_map;
use crate::daemon::{ActiveCallPermit, SessionGuard};
use crate::kill_switch::{KillSwitch, KillSwitchReport};
use crate::mux_sync::MuxSyncHandle;
use crate::parity::{
    PARITY_TOOLS, StartRoomIngress, StartRoomIngressError, lookup_tool, parse_start_room_ingress,
};
use crate::policy::{
    CallerContext, CallerTransport, ClaimedActor, PolicyDecision, PolicyError, RoomPolicy,
};
use crate::pty_audit::{PtyAuditEvent, PtyAuditLogger};
use crate::pty_grants::{
    MAX_PTY_GRANT_TTL_SECS, PtyGrantError, PtyGrantRequest, PtyGrantStore, PtyGrantSummary, PtyMode,
};
use crate::room_state::RoomMuxSignals;
use crate::speak_watcher::{
    SpeakBridgeError, SpeakMeetingAction, SpeakStateHandle, default_speak_control_socket_path,
    invoke_speak_meeting,
};

/// OwO Service RPC protocol version (`Service RPC v1`).
pub const SERVICE_RPC_VERSION: u32 = 1;

/// Forbidden secret keys in `config_write` payloads (mirrors `room.toml` Pillar 2 invariant).
const FORBIDDEN_CONFIG_KEYS: &[&str] = &["credential", "password", "secret", "token", "api_key"];

/// Tool definition advertised over `Service RPC v1` `service/describe`, matching
/// `owo-control`'s `owo-ipc::ServiceToolDef` wire schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceToolDef {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub destructive: bool,
    #[serde(default)]
    pub safety_kill_switch: bool,
}

/// Result returned by `Service RPC v1` `service/describe`, matching `owo-ipc::ServiceDescribeResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceDescribeResult {
    pub service: String,
    pub version: String,
    pub protocol_version: u32,
    pub tools: Vec<ServiceToolDef>,
}

/// Builds the canonical `Service RPC v1` [`ServiceDescribeResult`] directly from [`PARITY_TOOLS`].
#[must_use]
pub fn build_service_describe() -> ServiceDescribeResult {
    let tools = PARITY_TOOLS
        .iter()
        .map(|tool| ServiceToolDef {
            name: tool.mcp_tool.to_owned(),
            description: tool.description.to_owned(),
            input_schema: Value::Object(tool.input_schema()),
            read_only: tool.tier.is_read_only(),
            destructive: false,
            safety_kill_switch: tool.tier.is_safety_kill_switch(),
        })
        .collect();

    ServiceDescribeResult {
        service: SERVICE_ID.to_owned(),
        version: version().to_owned(),
        protocol_version: SERVICE_RPC_VERSION,
        tools,
    }
}

/// Structured fail-closed errors returned by [`ControlRpcDispatcher::call_action`].
#[derive(Debug, Error)]
pub enum RpcCallError {
    /// Policy denied the action (tampered/corrupt policy, unknown action, or explicit lockdown).
    #[error("POLICY_DENIED: {0}")]
    PolicyDenied(String),

    /// Untrusted MCP caller attempted to spoof `actor = "human"`.
    #[error("UNAUTHORIZED: {0}")]
    SpoofedHumanActor(String),

    /// Missing or invalid request arguments.
    #[error("INVALID_PARAMS: {0}")]
    InvalidParams(String),

    /// Pillar 5 approval verification failed (invalid/expired/replayed/mismatched BLAKE3).
    #[error("APPROVAL_FAILED: {0}")]
    Approval(#[from] ApprovalError),

    /// OwO Speak bridge transport is unavailable or returned an error.
    #[error("SPEAK_UNAVAILABLE: {0}")]
    SpeakBridge(#[from] SpeakBridgeError),

    /// Internal state lock or serialization error.
    #[error("INTERNAL_ERROR: {0}")]
    Internal(String),
}

impl RpcCallError {
    /// Converts this error into an `owo-ctl` [`ErrorObject`].
    #[must_use]
    pub fn to_error_object(&self) -> ErrorObject {
        match self {
            Self::PolicyDenied(msg) | Self::SpoofedHumanActor(msg) => {
                ErrorObject::new(ErrorCode::Unauthorized, msg.clone())
            }
            Self::InvalidParams(msg) => ErrorObject::new(ErrorCode::InvalidParams, msg.clone()),
            Self::Approval(err) => ErrorObject::new(ErrorCode::Unauthorized, err.to_string()),
            Self::SpeakBridge(SpeakBridgeError::SecurityViolation(msg)) => {
                ErrorObject::new(ErrorCode::Unauthorized, msg.clone())
            }
            Self::SpeakBridge(err) => ErrorObject::new(ErrorCode::InternalError, err.to_string()),
            Self::Internal(msg) => ErrorObject::new(ErrorCode::InternalError, msg.clone()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ActiveRoomSummary {
    room_id: String,
    ingress: StartRoomIngress,
    max_peers: u8,
    started_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
struct PeerSummary {
    peer_id: String,
    admitted_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
struct SharedTerminalSummary {
    pane_id: String,
    read_only: bool,
    remote_input_granted: bool,
    shared_at_unix_ms: u64,
    #[serde(skip)]
    grant_backed: bool,
}

struct ControlRpcState {
    approvals: AdmitApprovalStore,
    policy: RoomPolicy,
    active_room: Option<ActiveRoomSummary>,
    active_call_permit: Option<ActiveCallPermit>,
    peers: BTreeMap<String, PeerSummary>,
    shared_terminals: BTreeMap<String, SharedTerminalSummary>,
    recording_active: bool,
    config_overrides: BTreeMap<String, Value>,
    mux_seq: u64,
}

/// Socket configuration used by [`ControlRpcDispatcher`] to dispatch
/// `speak_meeting_start` / `speak_meeting_stop` actions.
#[derive(Debug, Clone)]
pub struct SpeakBridgeConfig {
    /// Optional `owod.sock` path for primary `command.invoke`.
    pub owod_socket_path: Option<PathBuf>,
    /// Pillar 1 fallback `speak/control.sock` path.
    pub speak_socket_path: Option<PathBuf>,
    /// Kernel peer authentication policy enforced on both sockets.
    pub peer_policy: PeerAuthPolicy,
}

impl Default for SpeakBridgeConfig {
    fn default() -> Self {
        Self {
            owod_socket_path: None,
            speak_socket_path: default_speak_control_socket_path(),
            peer_policy: PeerAuthPolicy::default(),
        }
    }
}

/// Thread-safe control-plane RPC dispatcher shared by `room/control.sock` and `owod.sock`.
#[derive(Clone)]
pub struct ControlRpcDispatcher {
    session_guard: SessionGuard,
    started: Instant,
    policy_path: Option<PathBuf>,
    speak_state: SpeakStateHandle,
    speak_bridge: Arc<SpeakBridgeConfig>,
    mux_sync: MuxSyncHandle,
    pty_grants: Arc<PtyGrantStore>,
    kill_switch: Arc<KillSwitch>,
    pty_audit: Option<Arc<PtyAuditLogger>>,
    state: Arc<Mutex<ControlRpcState>>,
}

impl ControlRpcDispatcher {
    /// Creates a dispatcher with an explicit [`AdmitApprovalStore`] and [`RoomPolicy`].
    #[must_use]
    pub fn new(
        session_guard: SessionGuard,
        approvals: AdmitApprovalStore,
        policy: RoomPolicy,
    ) -> Self {
        Self::build(session_guard, approvals, policy, None)
    }

    /// Creates a dispatcher that reloads `mcp-policy.toml` fail-closed from `policy_path` on
    /// every dispatch.
    #[must_use]
    pub fn with_policy_path(
        session_guard: SessionGuard,
        approvals: AdmitApprovalStore,
        policy_path: PathBuf,
    ) -> Self {
        let initial = RoomPolicy::load_or_fail_closed(&policy_path);
        Self::build(session_guard, approvals, initial, Some(policy_path))
    }

    /// Attaches a live [`SpeakStateHandle`] backed by the single shared `SpeakWatcher` slot.
    #[must_use]
    pub fn with_speak_state(mut self, speak_state: SpeakStateHandle) -> Self {
        self.speak_state = speak_state;
        self
    }

    /// Configures socket paths for `speak_meeting_start` / `speak_meeting_stop` dispatch.
    #[must_use]
    pub fn with_speak_bridge(mut self, speak_bridge: SpeakBridgeConfig) -> Self {
        self.speak_bridge = Arc::new(speak_bridge);
        self
    }

    /// Attaches an [`MuxSyncHandle`] for live `OwO Mux` sidebar session synchronization.
    #[must_use]
    pub fn with_mux_sync(mut self, mux_sync: MuxSyncHandle) -> Self {
        self.mux_sync = mux_sync;
        self
    }

    /// Attaches a shared [`PtyGrantStore`] for Phase 3 scoped terminal co-working.
    #[must_use]
    pub fn with_pty_grants(mut self, pty_grants: Arc<PtyGrantStore>) -> Self {
        self.pty_grants = pty_grants;
        self
    }

    /// Attaches a shared global [`KillSwitch`] for Phase 3 scoped terminal co-working.
    #[must_use]
    pub fn with_kill_switch(mut self, kill_switch: Arc<KillSwitch>) -> Self {
        self.kill_switch = kill_switch;
        self
    }

    /// Attaches a hardened [`PtyAuditLogger`] for Phase 3 terminal co-working events.
    #[must_use]
    pub fn with_pty_audit(mut self, pty_audit: Arc<PtyAuditLogger>) -> Self {
        self.pty_audit = Some(pty_audit);
        self
    }

    /// Returns the shared [`PtyGrantStore`].
    #[must_use]
    pub fn pty_grants(&self) -> &Arc<PtyGrantStore> {
        &self.pty_grants
    }

    /// Returns the shared global [`KillSwitch`].
    #[must_use]
    pub fn kill_switch(&self) -> &Arc<KillSwitch> {
        &self.kill_switch
    }

    /// Tears down any active room session, call permit, peer roster, and Phase 3 terminal
    /// co-working grants/streams during daemon shutdown (`lifecycle.quit`, `update.drain`, `SIGTERM`).
    pub fn shutdown_active_sessions(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.active_room = None;
            state.active_call_permit = None;
            state.peers.clear();
            state.shared_terminals.clear();
        }
        let _ = self
            .kill_switch
            .trigger(&self.pty_grants, self.pty_audit.as_deref());
    }

    /// Triggers the global terminal co-working [`KillSwitch`] (wired to `owo ui room`
    /// in-window kill-switch control/shortcut and `OwO Mux.app` workspace keybinding),
    /// revoking all grants, clearing shared terminals, and syncing `OwO Mux` status.
    #[must_use]
    pub fn trigger_kill_switch(&self) -> KillSwitchReport {
        let report = self
            .kill_switch
            .trigger(&self.pty_grants, self.pty_audit.as_deref());
        if let Ok(mut guard) = self.state.lock() {
            guard.shared_terminals.clear();
            let seq = next_mux_seq(&mut guard);
            let signals = self.derive_signals(&guard);
            drop(guard);
            self.mux_sync.sync_state_at(seq, signals);
        }
        report
    }

    /// Pushes the current derived room + `OwO Speak` recording state to `OwO Mux`.
    pub fn sync_mux_state(&self) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let seq = next_mux_seq(&mut guard);
        let signals = self.derive_signals(&guard);
        drop(guard);
        self.mux_sync.sync_state_at(seq, signals);
    }

    fn reconcile_shared_terminals(&self, state: &mut ControlRpcState) {
        let active_grants = self.pty_grants.active_grants(Instant::now());
        state.shared_terminals.retain(|pane_id, entry| {
            if !entry.grant_backed {
                return true;
            }
            let Ok(raw_sid) = pane_id.parse::<u64>() else {
                return false;
            };
            let matching: Vec<&crate::pty_grants::PtyGrant> = active_grants
                .iter()
                .filter(|g| g.mux_session_id.get() == raw_sid)
                .collect();
            if matching.is_empty() {
                return false;
            }
            let has_drive = matching.iter().any(|g| g.mode == PtyMode::Drive);
            entry.remote_input_granted = has_drive;
            entry.read_only = !has_drive;
            true
        });
    }

    fn derive_signals(&self, state: &ControlRpcState) -> RoomMuxSignals {
        let recording = self.speak_state.state().recording || state.recording_active;
        let guest_knocking = state.approvals.list().iter().any(|card| {
            card.action == "owo_room_admit_peer" && card.state == ApprovalCardState::Pending
        });
        let (grant_drive, grant_watch) = self.pty_grants.active_mode_flags(Instant::now());
        let drive_share_alert = grant_drive
            || state
                .shared_terminals
                .values()
                .any(|term| !term.grant_backed && term.remote_input_granted);
        let watch_share_active = grant_watch
            || state
                .shared_terminals
                .values()
                .any(|term| !term.grant_backed && !term.remote_input_granted);
        RoomMuxSignals {
            room_active: state.active_room.is_some(),
            ice_dropped: false,
            drive_share_alert,
            guest_knocking,
            watch_share_active,
            recording_active: recording,
        }
    }

    fn build(
        session_guard: SessionGuard,
        approvals: AdmitApprovalStore,
        policy: RoomPolicy,
        policy_path: Option<PathBuf>,
    ) -> Self {
        Self {
            session_guard,
            started: Instant::now(),
            policy_path,
            speak_state: SpeakStateHandle::inert(),
            speak_bridge: Arc::new(SpeakBridgeConfig::default()),
            mux_sync: MuxSyncHandle::disabled(),
            pty_grants: Arc::new(PtyGrantStore::new()),
            kill_switch: Arc::new(KillSwitch::new()),
            pty_audit: None,
            state: Arc::new(Mutex::new(ControlRpcState {
                approvals,
                policy,
                active_room: None,
                active_call_permit: None,
                peers: BTreeMap::new(),
                shared_terminals: BTreeMap::new(),
                recording_active: false,
                config_overrides: BTreeMap::new(),
                mux_seq: 0,
            })),
        }
    }

    /// Returns the canonical `Service RPC v1` `service/describe` payload derived from
    /// [`PARITY_TOOLS`].
    #[must_use]
    pub fn service_describe(&self) -> ServiceDescribeResult {
        build_service_describe()
    }

    /// Returns daemon uptime in whole seconds.
    #[must_use]
    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Confirms a pending Pillar 5 Micro-Approval Card on behalf of a human operator, enforcing
    /// anti-self-approval and returning the 256-bit single-use in-memory [`ApprovalToken`].
    pub fn confirm_approval(
        &self,
        approval_id: ApprovalId,
        confirmer_id: &str,
        is_human: bool,
    ) -> Result<(ApprovalCard, ApprovalToken), RpcCallError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| RpcCallError::Internal("control RPC state lock poisoned".to_owned()))?;
        let (card, token) = guard.approvals.confirm_approval(
            approval_id,
            confirmer_id,
            is_human,
            Instant::now(),
        )?;
        let mux_update = if card.action == "owo_room_admit_peer" {
            let seq = next_mux_seq(&mut guard);
            Some((seq, self.derive_signals(&guard)))
        } else {
            None
        };
        drop(guard);
        if let Some((seq, signals)) = mux_update {
            self.mux_sync.sync_state_at(seq, signals);
        }
        Ok((card, token))
    }

    /// Dispatches an `owo-ctl/v1` `command.invoke` request through the unified parity pipeline.
    pub fn handle_command_invoke(
        &self,
        params: &CommandInvokeParams,
        default_caller: &CallerContext,
    ) -> Result<Map<String, Value>, ErrorObject> {
        params.validate().map_err(|err| err.to_error_object())?;
        let mut args = params.arguments.clone();
        if let Some(ref token) = params.approval_token
            && matches!(args.get("approval_token"), None | Some(Value::Null))
        {
            args.insert("approval_token".to_owned(), Value::String(token.clone()));
        }
        let (caller, action_params) = extract_caller_and_params(args, default_caller);
        let output = self
            .call_action(&params.command, action_params, &caller)
            .map_err(|err| err.to_error_object())?;

        let result = CommandInvokeResult {
            command: params.command.clone(),
            service_id: SERVICE_ID.to_owned(),
            duration_ms: Some(0),
            output,
        };
        ctl_to_map(&result).map_err(|e| e.to_error_object())
    }

    /// Dispatches a `Service RPC v1` `ctl/call` or `tools/call` request through the unified
    /// parity pipeline.
    pub fn handle_ctl_call(
        &self,
        params: Map<String, Value>,
        default_caller: &CallerContext,
    ) -> Result<Map<String, Value>, RpcCallError> {
        let action_name = params
            .get("name")
            .or_else(|| params.get("action"))
            .or_else(|| params.get("command"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcCallError::InvalidParams(
                    "ctl/call requires string field 'name' (or 'action' / 'command')".to_owned(),
                )
            })?
            .to_owned();

        let raw_args = match params
            .get("arguments")
            .or_else(|| params.get("params"))
            .or_else(|| params.get("args"))
        {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => {
                return Err(RpcCallError::InvalidParams(
                    "ctl/call 'arguments' must be a JSON object".to_owned(),
                ));
            }
        };

        // Allow top-level caller metadata overrides (`actor` / `transport` / `caller_id`) so
        // MCP spoofing tests can exercise anti-spoofing over the wire.
        let mut merged_args = raw_args;
        for meta_key in [
            "actor",
            "transport",
            "caller_id",
            "approval_id",
            "approval_token",
        ] {
            if matches!(merged_args.get(meta_key), None | Some(Value::Null))
                && let Some(val) = params.get(meta_key)
            {
                merged_args.insert(meta_key.to_owned(), val.clone());
            }
        }

        let (caller, action_params) = extract_caller_and_params(merged_args, default_caller);
        self.call_action(&action_name, action_params, &caller)
    }

    /// Evaluates policy, enforces Pillar 5 BLAKE3-bound single-use approvals for `PromptUser`
    /// actions, bypasses approval prompts for `AllowSafety` kill-switches, and executes the
    /// requested action from [`PARITY_TOOLS`].
    pub fn call_action(
        &self,
        action_name: &str,
        mut params: Map<String, Value>,
        caller: &CallerContext,
    ) -> Result<Map<String, Value>, RpcCallError> {
        // Reload mcp-policy.toml outside the mutex so filesystem I/O never blocks kill-switches.
        let reloaded_policy = self
            .policy_path
            .as_deref()
            .map(RoomPolicy::load_or_fail_closed);

        let mut guard = self
            .state
            .lock()
            .map_err(|_| RpcCallError::Internal("control RPC state lock poisoned".to_owned()))?;

        if let Some(fresh_policy) = reloaded_policy {
            guard.policy = fresh_policy;
        }

        let decision = match guard.policy.evaluate(action_name, caller) {
            Ok(d) => d,
            Err(PolicyError::SpoofedHumanActor) => {
                return Err(RpcCallError::SpoofedHumanActor(
                    PolicyError::SpoofedHumanActor.to_string(),
                ));
            }
            Err(err) => return Err(RpcCallError::PolicyDenied(err.to_string())),
        };

        if let PolicyDecision::Deny { reason } = decision {
            return Err(RpcCallError::PolicyDenied(reason));
        }

        let Some(tool) = lookup_tool(action_name) else {
            return Err(RpcCallError::PolicyDenied(format!(
                "unknown room action '{action_name}'"
            )));
        };

        let approval_id_raw = take_opt_string(&mut params, "approval_id")?;
        let approval_token_raw =
            take_opt_string(&mut params, "approval_token")?.map(Zeroizing::new);

        // Parse & validate action parameters once before staging or consuming approvals.
        let parsed_action = parse_action_params(tool.action, &params)?;

        let mut verified_approval_id: Option<ApprovalId> = None;
        if decision == PolicyDecision::PromptUser {
            let canonical_payload = canonicalize_json(&Value::Object(params))?;
            match (approval_id_raw, approval_token_raw) {
                (None, None) => {
                    let metadata = ApprovalCardMetadata {
                        client_ip: None,
                        user_agent: sanitize_user_agent(Some(&caller.caller_id)),
                        peer_id: None,
                        display_name: None,
                    };
                    let card = guard.approvals.stage_request(
                        tool.mcp_tool,
                        &canonical_payload,
                        &caller.caller_id,
                        metadata,
                        Instant::now(),
                    )?;
                    let mux_update = if tool.mcp_tool == "owo_room_admit_peer" {
                        let seq = next_mux_seq(&mut guard);
                        Some((seq, self.derive_signals(&guard)))
                    } else {
                        None
                    };
                    drop(guard);
                    if let Some((seq, signals)) = mux_update {
                        self.mux_sync.sync_state_at(seq, signals);
                    }
                    return value_to_map(json!({
                        "status": "approval_required",
                        "approval_id": card.approval_id,
                        "action": card.action,
                        "payload_blake3": card.payload_blake3,
                        "state": card.state,
                        "expires_at_unix_ms": card.expires_at_unix_ms,
                    }));
                }
                (Some(id_str), Some(tok_str)) => {
                    let approval_id = ApprovalId::parse(&id_str)?;
                    let token = ApprovalToken::parse(tok_str.as_str())?;
                    let _ = guard.approvals.consume_token(
                        approval_id,
                        &token,
                        tool.mcp_tool,
                        &canonical_payload,
                        Instant::now(),
                    )?;
                    verified_approval_id = Some(approval_id);
                }
                _ => {
                    return Err(RpcCallError::InvalidParams(
                        "both 'approval_id' and 'approval_token' are required to execute an approved action"
                            .to_owned(),
                    ));
                }
            }
        } else if let Some(id_str) = approval_id_raw {
            verified_approval_id = Some(ApprovalId::parse(&id_str)?);
        }

        if matches!(
            parsed_action,
            ParsedAction::SpeakMeetingStart | ParsedAction::SpeakMeetingStop
        ) {
            // Release mutex before outbound `owod.sock` / `speak/control.sock` socket I/O.
            drop(guard);
            let action = match parsed_action {
                ParsedAction::SpeakMeetingStart => SpeakMeetingAction::Start,
                _ => SpeakMeetingAction::Stop,
            };
            let result = invoke_speak_meeting(
                action,
                self.speak_bridge.owod_socket_path.as_deref(),
                self.speak_bridge.speak_socket_path.as_deref(),
                &self.speak_bridge.peer_policy,
            )?;
            if let Some(active) = result.active {
                let mut cur = self.speak_state.state();
                cur.speak_available = true;
                cur.recording = active;
                self.speak_state.set_state(cur);
                self.sync_mux_state();
            }
            let status_str = match action {
                SpeakMeetingAction::Start => "started",
                SpeakMeetingAction::Stop => "stopped",
            };
            return value_to_map(json!({
                "status": status_str,
                "transport": result.transport,
                "active": result.active,
                "require_visible_indicator": REQUIRE_VISIBLE_REC_INDICATOR,
            }));
        }

        let (out, mux_effect) =
            self.execute_action(&mut guard, parsed_action, verified_approval_id)?;
        drop(guard);
        match mux_effect {
            MuxPostEffect::None => {}
            MuxPostEffect::Started {
                seq,
                room_id,
                signals,
            } => {
                self.mux_sync.on_room_started_at(seq, &room_id, signals);
            }
            MuxPostEffect::Sync { seq, signals } => {
                self.mux_sync.sync_state_at(seq, signals);
            }
            MuxPostEffect::Stopped { seq } => {
                self.mux_sync.on_room_stopped_at(seq);
            }
        }
        Ok(out)
    }

    fn execute_action(
        &self,
        state: &mut ControlRpcState,
        action: ParsedAction,
        verified_approval_id: Option<ApprovalId>,
    ) -> Result<(Map<String, Value>, MuxPostEffect), RpcCallError> {
        let mut mux_effect = MuxPostEffect::None;
        let val = match action {
            ParsedAction::Version => json!({
                "service": SERVICE_ID,
                "version": version(),
                "pid": std::process::id(),
                "protocol_semver": PROTOCOL_VERSION.to_string(),
                "service_rpc_version": SERVICE_RPC_VERSION,
            }),
            ParsedAction::Health => json!({
                "status": "ok",
                "service": SERVICE_ID,
                "version": version(),
                "uptime_secs": self.uptime_secs(),
                "active_call": self.session_guard.has_active_call(),
                "active_calls": self.session_guard.active_calls(),
                "zero_idle_ports": ZERO_IDLE_PORTS,
            }),
            ParsedAction::Status => {
                let rec = self.speak_state.state();
                json!({
                    "service": SERVICE_ID,
                    "version": version(),
                    "uptime_secs": self.uptime_secs(),
                    "active_call": self.session_guard.has_active_call(),
                    "active_calls": self.session_guard.active_calls(),
                    "room": state.active_room,
                    "peer_count": state.peers.len(),
                    "shared_terminal_count": state.shared_terminals.len(),
                    "recording_active": rec.recording || state.recording_active,
                    "speak_available": rec.speak_available,
                    "visible_rec_indicator": REQUIRE_VISIBLE_REC_INDICATOR,
                    "zero_idle_ports": ZERO_IDLE_PORTS,
                    "zero_cloud_relay": ZERO_CLOUD_RELAY,
                    "require_knocking_room": REQUIRE_KNOCKING_ROOM,
                })
            }
            ParsedAction::ListPeers => {
                let peers: Vec<&PeerSummary> = state.peers.values().collect();
                json!({ "peers": peers })
            }
            ParsedAction::GetRoomInfo => json!({
                "active": state.active_room.is_some(),
                "room": state.active_room,
                "peer_count": state.peers.len(),
                "zero_idle_ports": ZERO_IDLE_PORTS,
            }),
            ParsedAction::GetRecordingState => {
                let rec = self.speak_state.state();
                json!({
                    "recording": rec.recording || state.recording_active,
                    "speak_available": rec.speak_available,
                    "require_visible_indicator": REQUIRE_VISIBLE_REC_INDICATOR,
                })
            }
            ParsedAction::ListSharedTerminals => {
                self.reconcile_shared_terminals(state);
                let terminals: Vec<&SharedTerminalSummary> =
                    state.shared_terminals.values().collect();
                let grants: Vec<PtyGrantSummary> = self
                    .pty_grants
                    .active_grants(Instant::now())
                    .iter()
                    .map(PtyGrantSummary::from)
                    .collect();
                json!({
                    "terminals": terminals,
                    "grants": grants,
                    "kill_switch_active": self.kill_switch.is_triggered(),
                    "allow_unapproved_remote_input": ALLOW_UNAPPROVED_REMOTE_INPUT,
                })
            }
            ParsedAction::ListApprovals => {
                let cards = state.approvals.list();
                json!({ "approvals": cards })
            }
            ParsedAction::GetApproval { approval_id } => {
                let card = state
                    .approvals
                    .get(approval_id)
                    .ok_or(ApprovalError::NotFound)?;
                json!({ "approval": card })
            }
            ParsedAction::StartRoom { ingress, max_peers } => {
                let room_id = RoomId::generate()
                    .map_err(|err| RpcCallError::Internal(err.to_string()))?
                    .encode();
                let summary = ActiveRoomSummary {
                    room_id,
                    ingress,
                    max_peers,
                    started_at_unix_ms: current_unix_ms(),
                };
                if state.active_call_permit.is_none() {
                    state.active_call_permit = Some(self.session_guard.enter_call());
                }
                state.peers.clear();
                state.shared_terminals.clear();
                let _ = self.pty_grants.revoke_all("room_restarted");
                self.kill_switch.reset();
                let room_id_for_mux = summary.room_id.clone();
                state.active_room = Some(summary.clone());
                mux_effect = MuxPostEffect::Started {
                    seq: next_mux_seq(state),
                    room_id: room_id_for_mux,
                    signals: self.derive_signals(state),
                };
                json!({
                    "status": "started",
                    "room": summary,
                })
            }
            ParsedAction::AdmitPeer { peer_id } => {
                let entry = PeerSummary {
                    peer_id: peer_id.clone(),
                    admitted_at_unix_ms: current_unix_ms(),
                };
                state.peers.insert(peer_id, entry.clone());
                mux_effect = MuxPostEffect::Sync {
                    seq: next_mux_seq(state),
                    signals: self.derive_signals(state),
                };
                json!({
                    "status": "admitted",
                    "peer": entry,
                })
            }
            ParsedAction::ShareTerminal {
                pane_id,
                peer_id,
                peer_label,
                mode,
                ttl_secs,
            } => {
                const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
                if self.kill_switch.is_triggered() {
                    return Err(RpcCallError::PolicyDenied(
                        "terminal co-working kill-switch is active; restart room to re-enable"
                            .to_owned(),
                    ));
                }
                let now = Instant::now();
                let mut issued_grant: Option<PtyGrantSummary> = None;

                if let Ok(raw_sid) = pane_id.parse::<u64>()
                    && let Some(mux_session_id) = NonZeroU64::new(raw_sid)
                    && let Some(target_peer) = peer_id
                {
                    let approval_id = match verified_approval_id {
                        Some(id) => id,
                        None => {
                            if mode == PtyMode::Drive {
                                return Err(RpcCallError::InvalidParams(
                                    "drive mode requires a Pillar 5 approval_id (allow_unapproved_remote_input = false)"
                                        .to_owned(),
                                ));
                            }
                            ApprovalId::generate()
                                .map_err(|err| RpcCallError::Internal(err.to_string()))?
                        }
                    };
                    let ttl = Duration::from_secs(ttl_secs);
                    let grant = if mode == PtyMode::Drive
                        && self
                            .pty_grants
                            .lookup_active(&target_peer, mux_session_id, now)
                            .is_some()
                    {
                        self.pty_grants.elevate_to_drive(
                            &target_peer,
                            mux_session_id,
                            ttl,
                            approval_id,
                            now,
                        )
                    } else {
                        self.pty_grants.issue_grant(
                            PtyGrantRequest {
                                peer_id: target_peer,
                                mux_session_id,
                                mode,
                                ttl,
                                approval_id,
                                peer_label,
                            },
                            now,
                        )
                    }
                    .map_err(map_pty_grant_err)?;

                    if let Some(ref logger) = self.pty_audit {
                        logger.record_or_log(&PtyAuditEvent::GrantIssued {
                            peer_id: grant.peer_id.clone(),
                            mux_session_id: grant.mux_session_id.get(),
                            mode: grant.mode,
                            expires_at_unix_ms: grant.expires_at_unix_ms,
                        });
                    }
                    issued_grant = Some(PtyGrantSummary::from(&grant));
                } else if mode == PtyMode::Drive {
                    return Err(RpcCallError::InvalidParams(
                        "drive mode requires numeric NonZeroU64 pane_id, peer_id, and Pillar 5 approval_id"
                            .to_owned(),
                    ));
                }

                let entry = SharedTerminalSummary {
                    pane_id: pane_id.clone(),
                    read_only: mode == PtyMode::Watch,
                    remote_input_granted: mode == PtyMode::Drive,
                    shared_at_unix_ms: current_unix_ms(),
                    grant_backed: issued_grant.is_some(),
                };
                state.shared_terminals.insert(pane_id, entry.clone());
                self.reconcile_shared_terminals(state);
                mux_effect = MuxPostEffect::Sync {
                    seq: next_mux_seq(state),
                    signals: self.derive_signals(state),
                };
                json!({
                    "status": "shared",
                    "terminal": entry,
                    "grant": issued_grant,
                })
            }
            ParsedAction::ConfigWrite { key, value } => {
                state.config_overrides.insert(key.clone(), value.clone());
                json!({
                    "status": "updated",
                    "key": key,
                    "value": value,
                })
            }
            ParsedAction::StopRoom => {
                let was_active = state.active_room.take().is_some();
                state.active_call_permit = None;
                state.peers.clear();
                state.shared_terminals.clear();
                let _ = self
                    .kill_switch
                    .trigger(&self.pty_grants, self.pty_audit.as_deref());
                mux_effect = MuxPostEffect::Stopped {
                    seq: next_mux_seq(state),
                };
                json!({
                    "status": "stopped",
                    "was_active": was_active,
                    "zero_idle_ports": ZERO_IDLE_PORTS,
                })
            }
            ParsedAction::KickPeer { peer_id } => {
                let removed = state.peers.remove(&peer_id).is_some();
                let revoked_grants = self.pty_grants.revoke_peer(&peer_id, "peer_kicked");
                if let Some(ref logger) = self.pty_audit {
                    for grant in &revoked_grants {
                        logger.record_or_log(&PtyAuditEvent::GrantRevoked {
                            peer_id: grant.peer_id.clone(),
                            mux_session_id: grant.mux_session_id.get(),
                            reason: "peer_kicked".to_owned(),
                        });
                    }
                }
                self.reconcile_shared_terminals(state);
                mux_effect = MuxPostEffect::Sync {
                    seq: next_mux_seq(state),
                    signals: self.derive_signals(state),
                };
                json!({
                    "status": "kicked",
                    "peer_id": peer_id,
                    "was_present": removed,
                    "revoked_grant_count": revoked_grants.len(),
                })
            }
            ParsedAction::RevokeTerminalShare { pane_id, all } => {
                if all || pane_id == "*" {
                    let report = self
                        .kill_switch
                        .trigger(&self.pty_grants, self.pty_audit.as_deref());
                    let cleared = !state.shared_terminals.is_empty();
                    state.shared_terminals.clear();
                    mux_effect = MuxPostEffect::Sync {
                        seq: next_mux_seq(state),
                        signals: self.derive_signals(state),
                    };
                    json!({
                        "status": "revoked",
                        "pane_id": pane_id,
                        "was_shared": cleared || report.revoked_grant_count > 0,
                        "kill_switch_triggered": true,
                        "revoked_grant_count": report.revoked_grant_count,
                        "severed_stream_count": report.severed_stream_count,
                        "elapsed_ms": report.elapsed_ms,
                    })
                } else {
                    let removed = state.shared_terminals.remove(&pane_id).is_some();
                    let revoked_grants = if let Ok(raw_sid) = pane_id.parse::<u64>()
                        && let Some(sid) = NonZeroU64::new(raw_sid)
                    {
                        self.pty_grants.revoke_session(sid, "revoke_terminal_share")
                    } else {
                        Vec::new()
                    };
                    if let Some(ref logger) = self.pty_audit {
                        for grant in &revoked_grants {
                            logger.record_or_log(&PtyAuditEvent::GrantRevoked {
                                peer_id: grant.peer_id.clone(),
                                mux_session_id: grant.mux_session_id.get(),
                                reason: "revoke_terminal_share".to_owned(),
                            });
                        }
                    }
                    mux_effect = MuxPostEffect::Sync {
                        seq: next_mux_seq(state),
                        signals: self.derive_signals(state),
                    };
                    json!({
                        "status": "revoked",
                        "pane_id": pane_id,
                        "was_shared": removed || !revoked_grants.is_empty(),
                        "revoked_grant_count": revoked_grants.len(),
                    })
                }
            }
            ParsedAction::SpeakMeetingStart | ParsedAction::SpeakMeetingStop => {
                return Err(RpcCallError::Internal(
                    "speak meeting bridge actions are handled outside state lock".to_owned(),
                ));
            }
        };
        Ok((value_to_map(val)?, mux_effect))
    }
}

fn next_mux_seq(state: &mut ControlRpcState) -> u64 {
    state.mux_seq = state.mux_seq.saturating_add(1);
    state.mux_seq
}

enum MuxPostEffect {
    None,
    Started {
        seq: u64,
        room_id: String,
        signals: RoomMuxSignals,
    },
    Sync {
        seq: u64,
        signals: RoomMuxSignals,
    },
    Stopped {
        seq: u64,
    },
}

enum ParsedAction {
    Version,
    Health,
    Status,
    ListPeers,
    GetRoomInfo,
    GetRecordingState,
    ListSharedTerminals,
    ListApprovals,
    GetApproval {
        approval_id: ApprovalId,
    },
    StartRoom {
        ingress: StartRoomIngress,
        max_peers: u8,
    },
    AdmitPeer {
        peer_id: String,
    },
    ShareTerminal {
        pane_id: String,
        peer_id: Option<String>,
        peer_label: Option<String>,
        mode: PtyMode,
        ttl_secs: u64,
    },
    ConfigWrite {
        key: String,
        value: Value,
    },
    StopRoom,
    KickPeer {
        peer_id: String,
    },
    RevokeTerminalShare {
        pane_id: String,
        all: bool,
    },
    SpeakMeetingStart,
    SpeakMeetingStop,
}

fn parse_action_params(
    action: &str,
    params: &Map<String, Value>,
) -> Result<ParsedAction, RpcCallError> {
    match action {
        "version" => Ok(ParsedAction::Version),
        "health" => Ok(ParsedAction::Health),
        "status" => Ok(ParsedAction::Status),
        "list_peers" => Ok(ParsedAction::ListPeers),
        "get_room_info" => Ok(ParsedAction::GetRoomInfo),
        "get_recording_state" => Ok(ParsedAction::GetRecordingState),
        "list_shared_terminals" => Ok(ParsedAction::ListSharedTerminals),
        "list_approvals" => Ok(ParsedAction::ListApprovals),
        "stop_room" => Ok(ParsedAction::StopRoom),
        "speak_meeting_start" => Ok(ParsedAction::SpeakMeetingStart),
        "speak_meeting_stop" => Ok(ParsedAction::SpeakMeetingStop),
        "get_approval" => {
            let raw = require_non_empty_string(params, "approval_id")?;
            let approval_id = ApprovalId::parse(&raw)?;
            Ok(ParsedAction::GetApproval { approval_id })
        }
        "start_room" => {
            let ingress =
                parse_start_room_ingress(params).map_err(|err: StartRoomIngressError| {
                    RpcCallError::InvalidParams(err.to_string())
                })?;
            let max_peers = parse_opt_max_peers(params)?;
            Ok(ParsedAction::StartRoom { ingress, max_peers })
        }
        "admit_peer" => {
            let peer_id = params
                .get("peer_id")
                .or_else(|| params.get("knock_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RpcCallError::InvalidParams(
                        "admit_peer requires non-empty 'peer_id' or 'knock_id'".to_owned(),
                    )
                })?
                .to_owned();
            Ok(ParsedAction::AdmitPeer { peer_id })
        }
        "share_terminal" => {
            let pane_id = require_non_empty_string(params, "pane_id")?;
            let mode = match params.get("mode") {
                None | Some(Value::Null) => PtyMode::Watch,
                Some(Value::String(raw)) => PtyMode::parse(raw).ok_or_else(|| {
                    RpcCallError::InvalidParams(
                        "parameter 'mode' must be \"watch\" or \"drive\"".to_owned(),
                    )
                })?,
                Some(_) => {
                    return Err(RpcCallError::InvalidParams(
                        "parameter 'mode' must be a string".to_owned(),
                    ));
                }
            };
            if let Some(ro) = params.get("read_only") {
                match ro.as_bool() {
                    Some(true) => {}
                    Some(false) if mode == PtyMode::Drive => {}
                    Some(false) => {
                        return Err(RpcCallError::InvalidParams(
                            "share_terminal cannot disable read_only (allow_unapproved_remote_input = false)"
                                .to_owned(),
                        ));
                    }
                    None => {
                        return Err(RpcCallError::InvalidParams(
                            "parameter 'read_only' must be a boolean".to_owned(),
                        ));
                    }
                }
            }
            let peer_id = match params.get("peer_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(RpcCallError::InvalidParams(
                            "parameter 'peer_id' must not be empty".to_owned(),
                        ));
                    }
                    Some(trimmed.to_owned())
                }
                Some(_) => {
                    return Err(RpcCallError::InvalidParams(
                        "parameter 'peer_id' must be a string".to_owned(),
                    ));
                }
            };
            let peer_label = match params.get("peer_label") {
                None | Some(Value::Null) => None,
                Some(Value::String(raw)) => Some(raw.clone()),
                Some(_) => {
                    return Err(RpcCallError::InvalidParams(
                        "parameter 'peer_label' must be a string".to_owned(),
                    ));
                }
            };
            let ttl_secs = match params.get("ttl_secs") {
                None | Some(Value::Null) => 300,
                Some(Value::Number(n)) => {
                    let secs = n.as_u64().ok_or_else(|| {
                        RpcCallError::InvalidParams(
                            "parameter 'ttl_secs' must be a positive integer".to_owned(),
                        )
                    })?;
                    if secs == 0 || secs > MAX_PTY_GRANT_TTL_SECS {
                        return Err(RpcCallError::InvalidParams(format!(
                            "parameter 'ttl_secs' must be between 1 and {MAX_PTY_GRANT_TTL_SECS}"
                        )));
                    }
                    secs
                }
                Some(_) => {
                    return Err(RpcCallError::InvalidParams(
                        "parameter 'ttl_secs' must be an integer".to_owned(),
                    ));
                }
            };
            Ok(ParsedAction::ShareTerminal {
                pane_id,
                peer_id,
                peer_label,
                mode,
                ttl_secs,
            })
        }
        "revoke_terminal_share" => {
            let pane_id = require_non_empty_string(params, "pane_id")?;
            let all = match params.get("all") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => {
                    return Err(RpcCallError::InvalidParams(
                        "parameter 'all' must be a boolean".to_owned(),
                    ));
                }
            };
            Ok(ParsedAction::RevokeTerminalShare { pane_id, all })
        }
        "kick_peer" => {
            let peer_id = require_non_empty_string(params, "peer_id")?;
            Ok(ParsedAction::KickPeer { peer_id })
        }
        "config_write" => {
            let key = require_non_empty_string(params, "key")?;
            check_forbidden_config_key(&key)?;
            let value = params.get("value").cloned().ok_or_else(|| {
                RpcCallError::InvalidParams("config_write requires 'value'".to_owned())
            })?;
            scan_forbidden_config_value(&value)?;
            Ok(ParsedAction::ConfigWrite { key, value })
        }
        other => Err(RpcCallError::PolicyDenied(format!(
            "unknown room action '{other}'"
        ))),
    }
}

fn map_pty_grant_err(err: PtyGrantError) -> RpcCallError {
    match err {
        PtyGrantError::ApprovalReplay | PtyGrantError::ApprovalBindingMismatch => {
            RpcCallError::PolicyDenied(err.to_string())
        }
        PtyGrantError::LockPoisoned => RpcCallError::Internal(err.to_string()),
        other => RpcCallError::InvalidParams(other.to_string()),
    }
}

fn check_forbidden_config_key(key: &str) -> Result<(), RpcCallError> {
    let lower = key.to_ascii_lowercase();
    if FORBIDDEN_CONFIG_KEYS.iter().any(|k| lower.contains(k)) {
        return Err(RpcCallError::InvalidParams(format!(
            "forbidden secret key '{key}' in config_write (secrets belong in macOS Keychain)"
        )));
    }
    Ok(())
}

fn scan_forbidden_config_value(value: &Value) -> Result<(), RpcCallError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                check_forbidden_config_key(k)?;
                scan_forbidden_config_value(v)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                scan_forbidden_config_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn parse_opt_max_peers(params: &Map<String, Value>) -> Result<u8, RpcCallError> {
    let Some(val) = params.get("max_peers") else {
        return Ok(MAX_ROOM_PEERS);
    };
    let Some(raw) = val.as_u64() else {
        return Err(RpcCallError::InvalidParams(format!(
            "max_peers must be an integer in {MIN_ROOM_PEERS}..={MAX_ROOM_PEERS}"
        )));
    };
    let Ok(n) = u8::try_from(raw) else {
        return Err(RpcCallError::InvalidParams(format!(
            "max_peers ({raw}) out of allowed range {MIN_ROOM_PEERS}..={MAX_ROOM_PEERS}"
        )));
    };
    validate_max_peers(n).map_err(|err| RpcCallError::InvalidParams(err.to_string()))
}

fn require_non_empty_string(
    params: &Map<String, Value>,
    field: &'static str,
) -> Result<String, RpcCallError> {
    let Some(val) = params.get(field) else {
        return Err(RpcCallError::InvalidParams(format!(
            "missing required string parameter '{field}'"
        )));
    };
    let Some(s) = val.as_str() else {
        return Err(RpcCallError::InvalidParams(format!(
            "parameter '{field}' must be a string"
        )));
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(RpcCallError::InvalidParams(format!(
            "parameter '{field}' must not be empty"
        )));
    }
    Ok(trimmed.to_owned())
}

fn take_opt_string(
    params: &mut Map<String, Value>,
    field: &'static str,
) -> Result<Option<String>, RpcCallError> {
    match params.remove(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(RpcCallError::InvalidParams(format!(
            "parameter '{field}' must be a string"
        ))),
    }
}

fn extract_caller_and_params(
    mut params: Map<String, Value>,
    default_caller: &CallerContext,
) -> (CallerContext, Map<String, Value>) {
    let claimed_actor = match params.remove("actor").and_then(|v| match v {
        Value::String(s) => Some(s),
        _ => None,
    }) {
        Some(raw) => ClaimedActor::parse_opt(Some(&raw)),
        None => default_caller.claimed_actor,
    };

    // Never allow payload metadata to escalate trust away from `CallerTransport::Mcp`.
    // Trusted local control-plane proxies may only narrow transport down to `Mcp`.
    let requested_transport = params.remove("transport").and_then(|v| match v {
        Value::String(s) => Some(s),
        _ => None,
    });
    let transport = match default_caller.transport {
        CallerTransport::RemoteGuest => CallerTransport::RemoteGuest,
        CallerTransport::Mcp => match requested_transport.as_deref() {
            Some(s)
                if s.eq_ignore_ascii_case("guest") || s.eq_ignore_ascii_case("remote_guest") =>
            {
                CallerTransport::RemoteGuest
            }
            _ => CallerTransport::Mcp,
        },
        other => match requested_transport.as_deref() {
            Some(s)
                if s.eq_ignore_ascii_case("guest") || s.eq_ignore_ascii_case("remote_guest") =>
            {
                CallerTransport::RemoteGuest
            }
            Some(s) if s.eq_ignore_ascii_case("mcp") => CallerTransport::Mcp,
            _ => other,
        },
    };

    let caller_id = match params.remove("caller_id").and_then(|v| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    }) {
        Some(id) => id,
        None => default_caller.caller_id.clone(),
    };

    (
        CallerContext {
            transport,
            claimed_actor,
            caller_id,
        },
        params,
    )
}

fn value_to_map(val: Value) -> Result<Map<String, Value>, RpcCallError> {
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(RpcCallError::Internal("expected JSON object".to_owned())),
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctl_manifest::build_ability_manifest_with_policy;
    use crate::parity::ParityTier;

    #[test]
    fn ability_manifest_and_service_describe_match_parity_tools_1_to_1()
    -> Result<(), Box<dyn std::error::Error>> {
        let allow_policy = RoomPolicy::standard_loaded();
        let manifest = build_ability_manifest_with_policy(&allow_policy);
        let describe = build_service_describe();

        assert_eq!(describe.service, "room");
        assert_eq!(describe.protocol_version, SERVICE_RPC_VERSION);
        assert_eq!(manifest.commands.len(), PARITY_TOOLS.len());
        assert_eq!(describe.tools.len(), PARITY_TOOLS.len());

        for (idx, tool) in PARITY_TOOLS.iter().enumerate() {
            assert_eq!(manifest.commands[idx].name, tool.ctl_command);
            assert!(
                !manifest.commands[idx].requires_approval,
                "default Allow policy must advertise requires_approval = false for {}",
                tool.ctl_command
            );
            assert_eq!(describe.tools[idx].name, tool.mcp_tool);
            assert_eq!(describe.tools[idx].read_only, tool.tier.is_read_only());
            assert_eq!(
                describe.tools[idx].safety_kill_switch,
                tool.tier == ParityTier::AllowSafety
            );
        }

        let prompt_policy = RoomPolicy::parse_toml(
            "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
        )?;
        let prompt_manifest = build_ability_manifest_with_policy(&prompt_policy);
        for (idx, tool) in PARITY_TOOLS.iter().enumerate() {
            assert_eq!(
                prompt_manifest.commands[idx].requires_approval,
                prompt_policy.requires_approval_for_action(tool.action)
            );
        }
        Ok(())
    }

    #[test]
    fn ctl_call_executes_start_room_directly_under_default_allow_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        let dispatcher = ControlRpcDispatcher::new(
            SessionGuard::new(),
            AdmitApprovalStore::new(),
            RoomPolicy::standard_loaded(),
        );
        let agent = CallerContext::mcp("agent:default-open", ClaimedActor::Agent);

        let mut req = Map::new();
        req.insert("private".to_owned(), Value::Bool(true));
        let started = dispatcher.call_action("start_room", req, &agent)?;
        assert_eq!(
            started.get("status").and_then(Value::as_str),
            Some("started")
        );
        assert_eq!(
            started
                .get("room")
                .and_then(|r| r.get("ingress"))
                .and_then(|i| i.get("mode"))
                .and_then(Value::as_str),
            Some("private")
        );

        let stopped = dispatcher.call_action("stop_room", Map::new(), &agent)?;
        assert_eq!(
            stopped.get("status").and_then(Value::as_str),
            Some("stopped")
        );
        Ok(())
    }

    #[test]
    fn ctl_call_decodes_start_room_ingress_flags_and_enforces_approval_flow()
    -> Result<(), Box<dyn std::error::Error>> {
        let prompt_policy = RoomPolicy::parse_toml(
            "schema_version = 1\n[services.room]\nmode = \"prompt-user\"\n",
        )?;
        let dispatcher = ControlRpcDispatcher::new(
            SessionGuard::new(),
            AdmitApprovalStore::new(),
            prompt_policy,
        );
        let agent = CallerContext::mcp("agent:test", ClaimedActor::Agent);

        // 1. Start room with --private -> returns approval_required card (no token!).
        let mut req = Map::new();
        req.insert("private".to_owned(), Value::Bool(true));
        let staged = dispatcher.call_action("start_room", req.clone(), &agent)?;
        assert_eq!(
            staged.get("status").and_then(Value::as_str),
            Some("approval_required")
        );
        assert!(staged.get("approval_token").is_none());
        let id_str = staged
            .get("approval_id")
            .and_then(Value::as_str)
            .ok_or("missing approval_id")?
            .to_owned();
        let approval_id = ApprovalId::parse(&id_str)?;

        // 2. Human confirms card -> mints 256-bit single-use token.
        let (_card, token) = dispatcher.confirm_approval(approval_id, "human:host", true)?;
        let token_str = token.encode();

        // 3. Mutating ingress flag (--private -> --lan) fails BLAKE3 check!
        let mut mutated = Map::new();
        mutated.insert("lan".to_owned(), Value::Bool(true));
        mutated.insert("approval_id".to_owned(), Value::String(id_str.clone()));
        mutated.insert(
            "approval_token".to_owned(),
            Value::String(token_str.as_str().to_owned()),
        );
        assert!(matches!(
            dispatcher.call_action("start_room", mutated, &agent),
            Err(RpcCallError::Approval(ApprovalError::PayloadMismatch))
        ));

        // 4. Exact request succeeds once!
        let mut approved_req = req;
        approved_req.insert("approval_id".to_owned(), Value::String(id_str.clone()));
        approved_req.insert(
            "approval_token".to_owned(),
            Value::String(token_str.as_str().to_owned()),
        );
        let started = dispatcher.call_action("start_room", approved_req.clone(), &agent)?;
        assert_eq!(
            started.get("status").and_then(Value::as_str),
            Some("started")
        );
        assert_eq!(
            started
                .get("room")
                .and_then(|r| r.get("ingress"))
                .and_then(|i| i.get("mode"))
                .and_then(Value::as_str),
            Some("private")
        );

        // 5. Replaying same token fails closed.
        assert!(matches!(
            dispatcher.call_action("start_room", approved_req, &agent),
            Err(RpcCallError::Approval(ApprovalError::TokenAlreadyUsed))
        ));

        // 6. AllowSafety kill-switch executes immediately with zero approval card.
        let stopped = dispatcher.call_action("stop_room", Map::new(), &agent)?;
        assert_eq!(
            stopped.get("status").and_then(Value::as_str),
            Some("stopped")
        );
        assert_eq!(stopped.get("was_active"), Some(&Value::Bool(true)));
        Ok(())
    }
}
