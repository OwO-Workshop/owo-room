//! Zero-async, handrolled `owo-ctl/v1` bidirectional control protocol and hardened UDS
//! client/server crate for OwO products and `owod`.

pub mod client;
pub mod codec;
pub mod error;
pub mod io_poll;
pub mod logging;
pub mod model;
pub mod peer;
pub mod reconnect;
pub mod server;
#[cfg(any(test, feature = "sim"))]
pub mod sim;
pub mod transport;
pub mod version;

/// Canonical protocol identifier negotiated during `hello`.
pub const PROTOCOL_NAME: &str = "owo-ctl";

/// Current `owo-ctl` SemVer 2.0.0 wire protocol version string.
pub const PROTOCOL_VERSION_STR: &str = "2.0.0";

/// Minimum supported `owo-ctl` SemVer 2.0.0 wire protocol version string.
pub const MIN_PROTOCOL_VERSION_STR: &str = "2.0.0";

/// Current `owo-ctl` wire protocol version (`2.0.0`).
pub const PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(2, 0, 0);

/// Minimum supported `owo-ctl` wire protocol version (`2.0.0`).
pub const MIN_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::new(2, 0, 0);

/// Maximum `sockaddr_un.sun_path` length minus trailing NUL byte (`SPEC.md` §2.1).
pub const MAX_SUN_PATH_BYTES: usize = 103;

/// Maximum control-plane frame payload size in bytes (`256 KiB`, `SPEC.md` §3.1).
pub const MAX_FRAME_BYTES: usize = 262_144;

/// Maximum `event.emit` payload size in bytes (`4 KiB`, `SPEC.md` §6.7).
pub const MAX_EVENT_PAYLOAD_BYTES: usize = 4_096;

/// Maximum `state.publish` / `state.delta` payload size in bytes (`4 KiB`, `SPEC.md` §6.8).
pub const MAX_STATE_PAYLOAD_BYTES: usize = 4_096;

/// Maximum JSON nesting depth enforced before invoking `serde_json` (`SPEC.md` §3.1).
pub const MAX_JSON_DEPTH: usize = 64;

/// Mandatory frame #1 `hello` handshake deadline in milliseconds (`SPEC.md` §8).
pub const HANDSHAKE_TIMEOUT_MS: u64 = 2_000;

/// Per-frame write deadline in milliseconds (`SPEC.md` §8).
pub const WRITE_TIMEOUT_MS: u64 = 2_000;

/// Default keepalive ping interval in milliseconds (`SPEC.md` §8).
pub const PING_INTERVAL_MS: u64 = 15_000;

/// Default liveness deadline (3 missed pongs) in milliseconds (`SPEC.md` §8).
pub const LIVENESS_TIMEOUT_MS: u64 = 45_000;

/// Maximum concurrent in-flight requests per direction (`SPEC.md` §8).
pub const MAX_INFLIGHT_REQUESTS: usize = 32;

/// Maximum concurrent connections on `owod` (plus 4 reserved health slots, `SPEC.md` §8).
pub const MAX_CONNECTIONS: usize = 64;

/// Reserved health-probe connection overflow slots (`SPEC.md` §8).
pub const RESERVED_HEALTH_SLOTS: usize = 4;

pub use client::CtlClient;
pub use codec::{
    FRAME_HEADER_LEN, FrameDecoder, check_json_depth, decode_frame, decode_payload, encode_frame,
    read_frame, validate_frame_len, write_frame,
};
pub use error::{CtlError, ErrorCode, ErrorObject, is_valid_approval_id};
pub use io_poll::{DirWatcher, PollInterest, PollReady, SplitStream, wait_ready};
pub use logging::{
    DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, LogContext, LogLevel, LoggerConfig,
    MAX_MAX_FILE_MB, MAX_MAX_ROTATED_FILES, MIN_MAX_FILE_MB, MIN_MAX_ROTATED_FILES, OwoLogger,
    REDACTED, default_log_dir, format_rfc3339_utc, parse_owo_log_env, redact_fields,
};
pub use model::{
    AbilitiesGet, AbilitiesGetParams, AbilitiesGetResult, AbilityManifest, ApprovalCancel,
    ApprovalCancelParams, ApprovalCancelResult, ApprovalState, ApprovalStatus,
    ApprovalStatusParams, ApprovalStatusResult, ArtifactRef, CAPABILITY_LIFECYCLE, ClientIdentity,
    CommandInvoke,
    CommandInvokeParams, CommandInvokeResult, CommandSpec, ComponentActionParams,
    ComponentActionResult, ComponentInfo, ComponentList, ComponentListParams, ComponentListResult,
    ComponentRestartParams, ComponentStartParams, ComponentState, ComponentStopParams,
    ComponentUpdateRecord, ConfigChanged, ConfigChangedParams, ConfigGet, ConfigGetParams,
    ConfigGetResult, ConfigSet, ConfigSetParams, ConfigSetResult, ConfigValidate,
    ConfigValidateParams, ConfigValidateResult, ConfigValidationIssue, Envelope, EventEmit,
    EventEmitParams, EventLaggedParams, EventSpec, EventSubscribe, EventSubscribeParams,
    EventSubscribeResult, FleetHealthEntry, FleetHealthStatus, HealthGetParams, HealthGetResult,
    HealthReport, HealthReportParams, Hello, HelloParams, HelloResult, HelloSnapshot, HubDraining,
    HubDrainingParams, HubDrainingReason, HubHandoffMode, JobCancel, JobCancelParams,
    JobCancelResult, JobProgress, JobProgressParams, JobState, JobStatus, JobStatusParams,
    JobStatusResult, LastError, LifecycleCloseWindows, LifecycleCloseWindowsParams,
    LifecycleCloseWindowsResult, LifecycleQuit, LifecycleQuitParams, LifecycleQuitResult,
    MIN_NEGOTIATED_FRAME_BYTES, PeerRole, ProductAbilitiesRecord,
    ReadinessState, Register, RegisterParams, RegisterResult, RiskTier, ServiceHealthStatus,
    StateDelta, StateDeltaParams, StateEntry, StateGet, StateGetParams, StateGetResult,
    StatePublish, StatePublishParams, StateWatch, StateWatchParams, StateWatchResult,
    SubsystemHealth, SummaryState, SurfaceSpec, ThemePreset, ThemeSet, ThemeSetParams,
    ThemeSetResult, UiActiveSurface, UiActiveSurfaceParams, UiActiveSurfaceResult, UiClose,
    UiCloseParams, UiCloseResult, UiMode, UiOpen, UiOpenParams, UiOpenResult, UpdateApply, UpdateApplyOutcome, UpdateApplyParams,
    UpdateApplyResult, UpdateApplyServiceResult, UpdateChannel, UpdateCheck, UpdateCheckMode,
    UpdateCheckParams, UpdateCheckResult, UpdateDrain, UpdateDrainParams, UpdateDrainResult,
    UpdatePrepare, UpdatePrepareParams, UpdatePrepareResult, UpdateReadinessParams,
    UpdateServiceDiff, UpdateSource, UpdateStatus, UpdateStatusParams, UpdateStatusResult,
    event_topic_matches_service, is_valid_accent_hex, is_valid_artifact_id, is_valid_blake3_hex,
    is_valid_command_name, is_valid_config_file, is_valid_event_topic, is_valid_job_id,
    is_valid_job_progress_topic, is_valid_method_name, is_valid_mime_type, is_valid_service_id,
    is_valid_sha256_hex, is_valid_state_key, is_valid_surface_id, is_valid_topic_pattern,
    is_valid_update_plan_id, validate_artifact_path, verify_approval_peer_scope,
};
pub use peer::{
    AuditToken, CallerOrigin, INVALID_AUDIT_TOKEN, MAX_PID_ANCESTRY_HOPS, PeerAuthPolicy,
    PeerCodeSigningIdentity, VerifiedPeer, is_pid_descendant_of, parent_pid,
    validate_audit_token_fields, validate_peer_code_signing, verify_peer, verify_peer_with_policy,
};
pub use reconnect::{BackoffConfig, ReconnectMachine, ReconnectState};
pub use server::{CtlServerSession, ServerConfig, negotiate_hello};
#[cfg(any(test, feature = "sim"))]
pub use sim::{
    Clock, CtlListener, CtlTransport, InMemoryListener, InMemoryTransport, PeerAuth, SimClock,
    SimPeerAuth,
};
pub use transport::{
    CtlUnixListener, DEFAULT_LOCK_NAME, DEFAULT_SOCKET_NAME, connect_verified,
    connect_verified_with_policy, darwin_user_temp_dir, ensure_socket_dir, resolve_socket_path,
    resolve_socket_path_with, set_nosigpipe, validate_socket_path, verify_socket_dir,
    verify_socket_file,
};
pub use version::{
    DEFAULT_UPGRADE_CMD, LEGACY_V1_VERSION_STR, ProtocolCompat, ProtocolTransport, ProtocolVersion,
    ProtocolVersionParseError, UnsupportedVersionData, classify_compat, is_valid_semver_or_legacy,
    negotiate,
};
