//! Live `OwO Speak` recording auto-detection (`owod.sock` `state.watch` primary + Pillar 1
//! `speak/control.sock` `watch_events` NDJSON fallback + dormant `EVFILT_VNODE`) and host-only
//! 1-click `speak.meeting_start` / `speak.meeting_stop` bridge.
//!
//! Security & privacy invariants:
//! - `REQUIRE_VISIBLE_REC_INDICATOR = true` is enforced as a compile-time `const` invariant.
//! - Outbound WSS recording broadcasts serialize strictly `{"type":"recording_status","recording":<bool>}`
//!   and never forward transcripts, speaker names, PII, or `record_id`.
//! - A single shared watcher slot fans out state updates to all subscribers without multiplying
//!   socket connections.
//! - When `OwO Speak` is absent, the watcher sleeps on macOS `kqueue` `EVFILT_VNODE`
//!   (`owo_ctl::DirWatcher`) with zero busy-spin polling; stale sockets and immediate disconnects
//!   back off via `owo_ctl::ReconnectMachine`.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_ctl::{
    BackoffConfig, ClientIdentity, CommandInvokeParams, CtlClient, DirWatcher, Envelope,
    HANDSHAKE_TIMEOUT_MS, HelloParams, MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, PROTOCOL_NAME,
    PROTOCOL_VERSION, PeerAuthPolicy, PeerRole, PollInterest, ReconnectMachine, ReconnectState,
    StateDeltaParams, StateWatchParams, StateWatchResult, read_frame, set_nosigpipe,
    verify_peer_with_policy, wait_ready,
};
use owo_room_core::{REQUIRE_VISIBLE_REC_INDICATOR, SERVICE_ID, version};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::ctl_client::{is_security_error, to_map as ctl_to_map};
use crate::daemon::set_current_thread_utility_qos;

/// Target `owod` service identifier for `OwO Speak`.
pub const SPEAK_SERVICE_ID: &str = "speak";

/// Target `owod` `StateTable` key for `OwO Speak` runtime recording state.
pub const SPEAK_RUNTIME_STATE_KEY: &str = "runtime";

/// `owod.sock` `command.invoke` command name to start `OwO Speak` Meeting Mode.
pub const SPEAK_CMD_MEETING_START: &str = "speak.meeting_start";

/// `owod.sock` `command.invoke` command name to stop `OwO Speak` Meeting Mode.
pub const SPEAK_CMD_MEETING_STOP: &str = "speak.meeting_stop";

/// Pillar 1 `speak/control.sock` direct op name to start `OwO Speak` Meeting Mode.
pub const SPEAK_OP_MEETING_START: &str = "meeting.start";

/// Pillar 1 `speak/control.sock` direct op name to stop `OwO Speak` Meeting Mode.
pub const SPEAK_OP_MEETING_STOP: &str = "meeting.stop";

/// Maximum NDJSON line size accepted from `speak/control.sock` (`64 KiB`).
const MAX_SPEAK_NDJSON_LINE_BYTES: usize = 64 * 1024;

/// Poll slice on active sockets so shutdown remains responsive without busy-spinning.
const ACTIVE_POLL_SLICE: Duration = Duration::from_millis(50);

/// Kqueue `EVFILT_VNODE` wait slice while dormant so `stop()` returns promptly.
const DORMANT_VNODE_SLICE: Duration = Duration::from_millis(200);

/// Per-request I/O timeout for 1-click `speak_meeting_start` / `speak_meeting_stop` RPCs.
const BRIDGE_IO_TIMEOUT: Duration = Duration::from_secs(3);

/// Live `OwO Speak` availability and recording state observed by [`SpeakWatcher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeakRecordingState {
    /// `true` when `OwO Speak` is reachable (via `owod.sock` `speak.runtime` or `speak/control.sock`).
    pub speak_available: bool,
    /// `true` when `OwO Speak` is actively recording or dictating.
    pub recording: bool,
}

/// Host-only `OwO Speak` Meeting Mode bridge action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakMeetingAction {
    /// Start `OwO Speak` dual-channel Meeting Mode capture.
    Start,
    /// Stop `OwO Speak` dual-channel Meeting Mode capture.
    Stop,
}

impl SpeakMeetingAction {
    /// Returns the `owod.sock` `command.invoke` command name for this action.
    #[must_use]
    pub const fn owod_command(self) -> &'static str {
        match self {
            Self::Start => SPEAK_CMD_MEETING_START,
            Self::Stop => SPEAK_CMD_MEETING_STOP,
        }
    }

    /// Returns the Pillar 1 `speak/control.sock` direct `op` name for this action.
    #[must_use]
    pub const fn control_sock_op(self) -> &'static str {
        match self {
            Self::Start => SPEAK_OP_MEETING_START,
            Self::Stop => SPEAK_OP_MEETING_STOP,
        }
    }
}

/// Transport that fulfilled a host-only [`invoke_speak_meeting`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakBridgeTransport {
    /// Dispatched via `owod.sock` `command.invoke`.
    Owod,
    /// Dispatched via Pillar 1 `speak/control.sock` fallback.
    ControlSock,
}

/// Result returned by [`invoke_speak_meeting`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakBridgeResult {
    /// Transport used (`owod` or `control_sock`).
    pub transport: SpeakBridgeTransport,
    /// Reported meeting active state after the action, if returned by `OwO Speak`.
    pub active: Option<bool>,
}

/// Structured fail-closed errors returned by [`invoke_speak_meeting`].
#[derive(Debug, Error)]
pub enum SpeakBridgeError {
    /// Neither `owod.sock` nor `speak/control.sock` was available.
    #[error("OwO Speak is unavailable (neither owod.sock nor speak/control.sock reachable): {0}")]
    Unavailable(String),

    /// Socket failed symlink, permission (`0600`), or peer-authentication checks.
    #[error("OwO Speak socket security violation: {0}")]
    SecurityViolation(String),

    /// Remote socket returned a protocol or application error.
    #[error("OwO Speak bridge error: {0}")]
    Protocol(String),
}

/// Privacy-safe WSS payload emitted to call peers (`{"type":"recording_status","recording":<bool>}`).
///
/// Contains strictly the boolean `recording` flag — never transcripts, speaker names, PII, or `record_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RecordingStatusWire {
    #[serde(rename = "type")]
    pub msg_type: &'static str,
    pub recording: bool,
}

impl RecordingStatusWire {
    /// Constructs a privacy-safe `recording_status` wire frame.
    #[must_use]
    pub const fn new(recording: bool) -> Self {
        const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
        Self {
            msg_type: "recording_status",
            recording,
        }
    }

    /// Serializes this frame to a compact JSON string containing only `type` and `recording`.
    pub fn to_json_string(self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self)
    }
}

/// Derives the `recording` boolean from an `owod` `state.watch` / `state.delta` `speak.runtime`
/// payload.
///
/// - When `removed` is `true`, always resets to `false`.
/// - Otherwise returns `meeting_active || dictating` (defaulting missing/non-bool fields to `false`).
#[must_use]
pub fn derive_owod_recording(payload: Option<&Map<String, Value>>, removed: bool) -> bool {
    if removed {
        return false;
    }
    let Some(map) = payload else {
        return false;
    };
    let meeting_active = map
        .get("meeting_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let dictating = map
        .get("dictating")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    meeting_active || dictating
}

/// Returns `true` when an `OwO Speak` `ControlLiveState.live_state` label represents active
/// audio capture / recording or transcription.
#[must_use]
pub fn is_recording_live_state(live_state: &str) -> bool {
    matches!(
        live_state,
        "meeting" | "listening" | "processing" | "transcribing" | "command_mode"
    )
}

/// Parses a single NDJSON line from `speak/control.sock` `watch_events`
/// (`{"ok":true,"data":<ControlEvent>}`).
///
/// Returns `Some(recording)` for:
/// - `"kind": "state_changed"` -> `is_recording_live_state(data.state.live_state)`
/// - `"kind": "meeting_state_changed"` -> `data.active`
///
/// Ignores non-recording events (`dictation_committed`, `meeting_detected`, `feedback_flagged`)
/// and malformed/non-ok frames without retaining transcripts, PII, or `record_id`.
#[must_use]
pub fn parse_control_sock_event_line(line: &str) -> Option<bool> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(trimmed).ok()?;
    let obj = parsed.as_object()?;
    if obj.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let data = obj.get("data")?.as_object()?;
    let kind = data.get("kind")?.as_str()?;
    match kind {
        "state_changed" => {
            let live_state = data
                .get("state")
                .and_then(Value::as_object)
                .and_then(|s| s.get("live_state"))
                .and_then(Value::as_str)?;
            Some(is_recording_live_state(live_state))
        }
        "meeting_state_changed" => data.get("active").and_then(Value::as_bool),
        _ => None,
    }
}

/// Returns the canonical Pillar 1 `speak/control.sock` path under `$HOME`:
/// `~/Library/Application Support/owo/speak/control.sock`.
#[must_use]
pub fn default_speak_control_socket_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("owo")
            .join("speak")
            .join("control.sock"),
    )
}

/// Configuration for [`SpeakWatcher`].
#[derive(Debug, Clone)]
pub struct SpeakWatcherConfig {
    /// Optional `owod.sock` path (primary `state.watch` path).
    pub owod_socket_path: Option<PathBuf>,
    /// Optional Pillar 1 fallback `speak/control.sock` path.
    pub speak_socket_path: Option<PathBuf>,
    /// Kernel peer authentication policy enforced on both sockets.
    pub peer_policy: PeerAuthPolicy,
}

impl SpeakWatcherConfig {
    /// Creates a [`SpeakWatcherConfig`] with default fail-closed peer authentication.
    #[must_use]
    pub fn new(owod_socket_path: Option<PathBuf>, speak_socket_path: Option<PathBuf>) -> Self {
        Self {
            owod_socket_path,
            speak_socket_path,
            peer_policy: PeerAuthPolicy::default(),
        }
    }
}

struct WatcherSharedState {
    current: SpeakRecordingState,
    subscribers: Vec<mpsc::Sender<SpeakRecordingState>>,
}

struct SpeakWatcherShared {
    inner: Mutex<WatcherSharedState>,
    connections_opened: AtomicU64,
    dormant_vnode_waits: AtomicU64,
    backoff_waits: AtomicU64,
}

impl SpeakWatcherShared {
    fn new() -> Self {
        Self {
            inner: Mutex::new(WatcherSharedState {
                current: SpeakRecordingState::default(),
                subscribers: Vec::new(),
            }),
            connections_opened: AtomicU64::new(0),
            dormant_vnode_waits: AtomicU64::new(0),
            backoff_waits: AtomicU64::new(0),
        }
    }

    fn current(&self) -> SpeakRecordingState {
        match self.inner.lock() {
            Ok(guard) => guard.current,
            Err(poisoned) => poisoned.into_inner().current,
        }
    }

    fn publish(&self, next: SpeakRecordingState) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.current == next {
            return;
        }
        guard.current = next;
        guard.subscribers.retain(|tx| tx.send(next).is_ok());
    }

    fn subscribe(&self) -> mpsc::Receiver<SpeakRecordingState> {
        let (tx, rx) = mpsc::channel();
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let _ = tx.send(guard.current);
        guard.subscribers.push(tx);
        rx
    }

    fn clear_subscribers(&self) {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.subscribers.clear();
    }
}

/// Single shared background watcher slot for `OwO Speak` recording state.
///
/// Multiple subscribers and rooms share this single underlying socket connection; when
/// `OwO Speak` is absent, the watcher sleeps on macOS `kqueue` `EVFILT_VNODE`.
pub struct SpeakWatcher {
    shared: Arc<SpeakWatcherShared>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SpeakWatcher {
    /// Spawns the single shared `OwO Speak` watcher thread on `QOS_CLASS_UTILITY`.
    pub fn start(config: SpeakWatcherConfig) -> io::Result<Self> {
        const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
        let shared = Arc::new(SpeakWatcherShared::new());
        let shutdown = Arc::new(AtomicBool::new(false));
        let shared_bg = Arc::clone(&shared);
        let shutdown_bg = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("owo-room-speak-watch".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                run_speak_watcher_loop(&config, &shared_bg, &shutdown_bg);
            })?;

        Ok(Self {
            shared,
            shutdown,
            handle: Some(handle),
        })
    }

    /// Returns a lightweight cloneable reader handle sharing this watcher slot.
    #[must_use]
    pub fn handle(&self) -> SpeakStateHandle {
        SpeakStateHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Subscribes to live [`SpeakRecordingState`] updates on this single shared watcher slot.
    ///
    /// Immediately delivers the current state snapshot, then every subsequent transition.
    #[must_use]
    pub fn subscribe(&self) -> mpsc::Receiver<SpeakRecordingState> {
        self.shared.subscribe()
    }

    /// Returns the total number of upstream socket connections opened by this watcher slot.
    #[must_use]
    pub fn connections_opened(&self) -> u64 {
        self.shared.connections_opened.load(Ordering::Acquire)
    }

    /// Returns the number of dormant `EVFILT_VNODE` waits performed while Speak was absent.
    #[must_use]
    pub fn dormant_vnode_waits(&self) -> u64 {
        self.shared.dormant_vnode_waits.load(Ordering::Acquire)
    }

    /// Returns the number of backoff sleeps performed after stale-socket or disconnect errors.
    #[must_use]
    pub fn backoff_waits(&self) -> u64 {
        self.shared.backoff_waits.load(Ordering::Acquire)
    }

    /// Signals the background watcher thread to exit and joins it.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.shared.clear_subscribers();
    }
}

impl Drop for SpeakWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Cloneable read handle backed by a single [`SpeakWatcher`] slot.
#[derive(Clone)]
pub struct SpeakStateHandle {
    shared: Arc<SpeakWatcherShared>,
}

impl SpeakStateHandle {
    /// Creates an inert handle (used in unit tests without a background watcher).
    #[must_use]
    pub fn inert() -> Self {
        Self {
            shared: Arc::new(SpeakWatcherShared::new()),
        }
    }

    /// Returns the latest [`SpeakRecordingState`].
    #[must_use]
    pub fn state(&self) -> SpeakRecordingState {
        self.shared.current()
    }

    /// Updates state directly (for tests or local bridge synchronization).
    pub fn set_state(&self, next: SpeakRecordingState) {
        self.shared.publish(next);
    }
}

/// Dispatches a host-only `speak_meeting_start` or `speak_meeting_stop` command via
/// `owod.sock` `command.invoke`, falling back to Pillar 1 `speak/control.sock` when `owod.sock`
/// is unavailable or does not route `speak`.
pub fn invoke_speak_meeting(
    action: SpeakMeetingAction,
    owod_socket_path: Option<&Path>,
    speak_socket_path: Option<&Path>,
    peer_policy: &PeerAuthPolicy,
) -> Result<SpeakBridgeResult, SpeakBridgeError> {
    let mut owod_err: Option<String> = None;

    if let Some(owod_path) = owod_socket_path
        && owod_path.exists()
    {
        match invoke_via_owod(owod_path, action, peer_policy) {
            Ok(result) => return Ok(result),
            Err(SpeakBridgeError::SecurityViolation(msg)) => {
                return Err(SpeakBridgeError::SecurityViolation(msg));
            }
            Err(err) => {
                owod_err = Some(err.to_string());
            }
        }
    }

    let Some(speak_path) = speak_socket_path else {
        let reason =
            owod_err.unwrap_or_else(|| "speak/control.sock path is not configured".to_owned());
        return Err(SpeakBridgeError::Unavailable(reason));
    };
    if !speak_path.exists() {
        let reason = owod_err
            .unwrap_or_else(|| format!("speak/control.sock not found at {}", speak_path.display()));
        return Err(SpeakBridgeError::Unavailable(reason));
    }

    invoke_via_control_sock(speak_path, action, peer_policy)
}

fn invoke_via_owod(
    owod_path: &Path,
    action: SpeakMeetingAction,
    peer_policy: &PeerAuthPolicy,
) -> Result<SpeakBridgeResult, SpeakBridgeError> {
    let mut client = CtlClient::connect_with_policy(owod_path, BRIDGE_IO_TIMEOUT, peer_policy)
        .map_err(|err| {
            if is_security_error(&err) {
                SpeakBridgeError::SecurityViolation(err.to_string())
            } else {
                SpeakBridgeError::Unavailable(err.to_string())
            }
        })?;

    let hello = build_hello_params(&["command.invoke"]);
    client.handshake(&hello).map_err(|err| {
        if is_security_error(&err) {
            SpeakBridgeError::SecurityViolation(err.to_string())
        } else {
            SpeakBridgeError::Protocol(err.to_string())
        }
    })?;

    let params = CommandInvokeParams {
        command: action.owod_command().to_owned(),
        arguments: Map::new(),
        approval_token: None,
        timeout_ms: Some(BRIDGE_IO_TIMEOUT.as_millis() as u64),
    };
    let map = ctl_to_map(&params).map_err(|err| SpeakBridgeError::Protocol(err.to_string()))?;
    let resp = client
        .call("command.invoke", map)
        .map_err(|err| SpeakBridgeError::Protocol(err.to_string()))?;

    let active = extract_active_bool(&Value::Object(resp));
    Ok(SpeakBridgeResult {
        transport: SpeakBridgeTransport::Owod,
        active,
    })
}

fn invoke_via_control_sock(
    speak_socket_path: &Path,
    action: SpeakMeetingAction,
    peer_policy: &PeerAuthPolicy,
) -> Result<SpeakBridgeResult, SpeakBridgeError> {
    // Primary Pillar 1 frame: `{"op":"command.invoke","command":"speak.meeting_start","arguments":{}}\n`.
    let cmd_frame = json!({
        "op": "command.invoke",
        "command": action.owod_command(),
        "arguments": {}
    });
    match send_control_sock_oneshot(speak_socket_path, &cmd_frame, peer_policy) {
        Ok(data) => {
            return Ok(SpeakBridgeResult {
                transport: SpeakBridgeTransport::ControlSock,
                active: extract_active_bool(&data),
            });
        }
        Err(SpeakBridgeError::SecurityViolation(msg)) => {
            return Err(SpeakBridgeError::SecurityViolation(msg));
        }
        Err(_) => {
            // Fall back to direct `{"op":"meeting.start"}\n` / `{"op":"meeting.stop"}\n`.
        }
    }

    let op_frame = json!({ "op": action.control_sock_op() });
    let data = send_control_sock_oneshot(speak_socket_path, &op_frame, peer_policy)?;
    Ok(SpeakBridgeResult {
        transport: SpeakBridgeTransport::ControlSock,
        active: extract_active_bool(&data),
    })
}

fn extract_active_bool(data: &Value) -> Option<bool> {
    data.as_object().and_then(|obj| {
        obj.get("active").and_then(Value::as_bool).or_else(|| {
            obj.get("output")
                .and_then(Value::as_object)
                .and_then(|out| out.get("active"))
                .and_then(Value::as_bool)
        })
    })
}

fn send_control_sock_oneshot(
    socket_path: &Path,
    frame: &Value,
    peer_policy: &PeerAuthPolicy,
) -> Result<Value, SpeakBridgeError> {
    let mut stream =
        connect_verified_speak_socket(socket_path, peer_policy, Some(BRIDGE_IO_TIMEOUT))?;
    let mut wire =
        serde_json::to_vec(frame).map_err(|err| SpeakBridgeError::Protocol(err.to_string()))?;
    wire.push(b'\n');
    stream
        .write_all(&wire)
        .and_then(|()| stream.flush())
        .map_err(|err| SpeakBridgeError::Protocol(format!("write failed: {err}")))?;

    let line = read_bounded_ndjson_line(&mut stream, MAX_SPEAK_NDJSON_LINE_BYTES)
        .map_err(|err| SpeakBridgeError::Protocol(format!("read failed: {err}")))?
        .ok_or_else(|| {
            SpeakBridgeError::Protocol("unexpected EOF from speak/control.sock".to_owned())
        })?;

    let parsed: Value = serde_json::from_str(&line)
        .map_err(|err| SpeakBridgeError::Protocol(format!("invalid JSON reply: {err}")))?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| SpeakBridgeError::Protocol("expected JSON object reply".to_owned()))?;
    if obj.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(obj.get("data").cloned().unwrap_or(Value::Null))
    } else {
        let msg = obj
            .get("error")
            .and_then(Value::as_object)
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("speak/control.sock returned ok=false");
        Err(SpeakBridgeError::Protocol(msg.to_owned()))
    }
}

fn build_hello_params(capabilities: &[&str]) -> HelloParams {
    HelloParams {
        protocol: PROTOCOL_NAME.to_owned(),
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        spec_version: None,
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        role: PeerRole::Product,
        client: ClientIdentity {
            service_id: Some(SERVICE_ID.to_owned()),
            version: version().to_owned(),
            pid: std::process::id(),
            instance_id: format!("owo-roomd-speak-watch-{}", std::process::id()),
        },
        capabilities: capabilities.iter().map(|s| (*s).to_owned()).collect(),
    }
}

/// Connects to `speak/control.sock` with symlink rejection, `0600` mode check, `SO_NOSIGPIPE`,
/// optional I/O timeouts, and kernel `getpeereid()` + `LOCAL_PEERTOKEN` verification.
fn connect_verified_speak_socket(
    socket_path: &Path,
    peer_policy: &PeerAuthPolicy,
    timeout: Option<Duration>,
) -> Result<UnixStream, SpeakBridgeError> {
    let meta = fs::symlink_metadata(socket_path).map_err(|err| {
        SpeakBridgeError::Unavailable(format!("{}: {err}", socket_path.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "refusing symlinked speak/control.sock at {}",
            socket_path.display()
        )));
    }
    if !meta.file_type().is_socket() {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "expected Unix socket at {}",
            socket_path.display()
        )));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SpeakBridgeError::SecurityViolation(format!(
            "insecure permissions {mode:04o} on {}",
            socket_path.display()
        )));
    }

    let stream = UnixStream::connect(socket_path).map_err(|err| {
        SpeakBridgeError::Unavailable(format!("{}: {err}", socket_path.display()))
    })?;
    set_nosigpipe(stream.as_raw_fd())
        .map_err(|err| SpeakBridgeError::Protocol(format!("SO_NOSIGPIPE failed: {err}")))?;
    if let Some(t) = timeout {
        stream
            .set_read_timeout(Some(t))
            .map_err(|err| SpeakBridgeError::Protocol(format!("set_read_timeout failed: {err}")))?;
        stream.set_write_timeout(Some(t)).map_err(|err| {
            SpeakBridgeError::Protocol(format!("set_write_timeout failed: {err}"))
        })?;
    }
    verify_peer_with_policy(stream.as_raw_fd(), peer_policy)
        .map_err(|err| SpeakBridgeError::SecurityViolation(err.to_string()))?;
    Ok(stream)
}

enum OwodWatchOutcome {
    /// Cleanly exited or disconnected after serving `speak.runtime` events.
    Disconnected,
    /// `owod` connected, but `speak.runtime` is not published via `owod` -> try Pillar 1 fallback.
    SpeakNotPublished,
    /// `owod.sock` was unavailable or failed transiently.
    Unavailable,
    /// Fail-closed security violation on `owod.sock`.
    SecurityViolation,
}

fn run_speak_watcher_loop(
    config: &SpeakWatcherConfig,
    shared: &SpeakWatcherShared,
    shutdown: &AtomicBool,
) {
    let mut vnode_watcher: Option<(PathBuf, DirWatcher)> = None;
    let mut reconnect = ReconnectMachine::new(
        BackoffConfig::default(),
        u64::from(std::process::id()) ^ 0x5350_4541_4B00_0001,
    );

    while !shutdown.load(Ordering::Acquire) {
        let mut attempted_existing_socket = false;
        let mut had_active_session = false;

        // 1. Primary path: `owod.sock` `state.watch` (`service_id: "speak", key: "runtime"`).
        if let Some(ref owod_path) = config.owod_socket_path
            && owod_path.exists()
        {
            attempted_existing_socket = true;
            reconnect.on_connect_start();
            match run_owod_watch_session(owod_path, config, shared, shutdown) {
                OwodWatchOutcome::Disconnected => {
                    had_active_session = true;
                    reconnect.on_handshake_complete();
                    shared.publish(SpeakRecordingState::default());
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                }
                OwodWatchOutcome::SpeakNotPublished | OwodWatchOutcome::Unavailable => {
                    // Fall through to Pillar 1 `speak/control.sock`.
                }
                OwodWatchOutcome::SecurityViolation => {
                    shared.publish(SpeakRecordingState::default());
                    return;
                }
            }
        }

        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // 2. Pillar 1 fallback: `~/Library/Application Support/owo/speak/control.sock` `watch_events`.
        if let Some(ref speak_path) = config.speak_socket_path
            && speak_path.exists()
        {
            attempted_existing_socket = true;
            reconnect.on_connect_start();
            match run_control_sock_watch_session(speak_path, config, shared, shutdown) {
                Ok(()) => {
                    had_active_session = true;
                    reconnect.on_handshake_complete();
                    shared.publish(SpeakRecordingState::default());
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                }
                Err(SpeakBridgeError::SecurityViolation(_)) => {
                    shared.publish(SpeakRecordingState::default());
                    return;
                }
                Err(_) => {
                    shared.publish(SpeakRecordingState::default());
                }
            }
        }

        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // 3. If a socket existed on disk (stale socket, failed connect, or immediate disconnect),
        //    back off via `ReconnectMachine` instead of spinning 100% CPU.
        if attempted_existing_socket || had_active_session {
            shared.publish(SpeakRecordingState::default());
            wait_backoff_or_vnode(&mut reconnect, config, &mut vnode_watcher, shared, shutdown);
            continue;
        }

        // 4. Dormant `EVFILT_VNODE` wait when neither socket exists on disk (zero busy-spin).
        shared.publish(SpeakRecordingState::default());
        wait_dormant_vnode(config, &mut vnode_watcher, shared, shutdown);
    }

    shared.publish(SpeakRecordingState::default());
}

fn run_owod_watch_session(
    owod_path: &Path,
    config: &SpeakWatcherConfig,
    shared: &SpeakWatcherShared,
    shutdown: &AtomicBool,
) -> OwodWatchOutcome {
    let connect_timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
    let mut client =
        match CtlClient::connect_with_policy(owod_path, connect_timeout, &config.peer_policy) {
            Ok(c) => c,
            Err(err) => {
                return if is_security_error(&err) {
                    OwodWatchOutcome::SecurityViolation
                } else {
                    OwodWatchOutcome::Unavailable
                };
            }
        };

    let hello = build_hello_params(&["state.watch"]);
    if let Err(err) = client.handshake(&hello) {
        return if is_security_error(&err) {
            OwodWatchOutcome::SecurityViolation
        } else {
            OwodWatchOutcome::Unavailable
        };
    }

    let watch_params = StateWatchParams {
        service_id: Some(SPEAK_SERVICE_ID.to_owned()),
        key: Some(SPEAK_RUNTIME_STATE_KEY.to_owned()),
    };
    let Ok(params_map) = ctl_to_map(&watch_params) else {
        return OwodWatchOutcome::Unavailable;
    };
    let result_map = match client.call("state.watch", params_map) {
        Ok(m) => m,
        Err(err) => {
            return if is_security_error(&err) {
                OwodWatchOutcome::SecurityViolation
            } else {
                OwodWatchOutcome::SpeakNotPublished
            };
        }
    };

    let watch_result = match serde_json::from_value::<StateWatchResult>(Value::Object(result_map)) {
        Ok(r) if r.subscribed => r,
        _ => return OwodWatchOutcome::SpeakNotPublished,
    };

    let speak_entry = watch_result
        .snapshot
        .iter()
        .find(|e| e.service_id == SPEAK_SERVICE_ID && e.key == SPEAK_RUNTIME_STATE_KEY);

    if let Some(entry) = speak_entry {
        shared.connections_opened.fetch_add(1, Ordering::AcqRel);
        let recording = derive_owod_recording(Some(&entry.payload), false);
        shared.publish(SpeakRecordingState {
            speak_available: true,
            recording,
        });
    } else if config
        .speak_socket_path
        .as_deref()
        .is_some_and(Path::exists)
    {
        // `owod` is running, but `speak.runtime` is not published via `owod`; use Pillar 1 fallback.
        return OwodWatchOutcome::SpeakNotPublished;
    } else {
        shared.connections_opened.fetch_add(1, Ordering::AcqRel);
    }

    let max_frame_bytes = client.max_frame_bytes().min(MAX_FRAME_BYTES);
    let mut stream = client.into_inner();

    while !shutdown.load(Ordering::Acquire) {
        let ready = match wait_ready(
            stream.as_raw_fd(),
            PollInterest::Readable,
            ACTIVE_POLL_SLICE,
        ) {
            Ok(r) => r,
            Err(_) => return OwodWatchOutcome::Disconnected,
        };
        if !ready.readable && !ready.hangup {
            continue;
        }

        let frame = match read_frame(&mut stream, max_frame_bytes) {
            Ok(env) => env,
            Err(_) => return OwodWatchOutcome::Disconnected,
        };

        if let Envelope::Notify { method, params, .. } = frame
            && method == "state.delta"
            && let Ok(delta) = serde_json::from_value::<StateDeltaParams>(Value::Object(params))
            && delta.service_id == SPEAK_SERVICE_ID
            && delta.key == SPEAK_RUNTIME_STATE_KEY
        {
            let recording = derive_owod_recording(delta.payload.as_ref(), delta.removed);
            shared.publish(SpeakRecordingState {
                speak_available: !delta.removed,
                recording,
            });
        }
    }

    OwodWatchOutcome::Disconnected
}

fn run_control_sock_watch_session(
    speak_socket_path: &Path,
    config: &SpeakWatcherConfig,
    shared: &SpeakWatcherShared,
    shutdown: &AtomicBool,
) -> Result<(), SpeakBridgeError> {
    let mut stream = connect_verified_speak_socket(speak_socket_path, &config.peer_policy, None)?;
    stream
        .write_all(b"{\"op\":\"watch_events\"}\n")
        .and_then(|()| stream.flush())
        .map_err(|err| SpeakBridgeError::Protocol(format!("watch_events write failed: {err}")))?;

    shared.connections_opened.fetch_add(1, Ordering::AcqRel);
    shared.publish(SpeakRecordingState {
        speak_available: true,
        recording: false,
    });

    let mut pending = Vec::new();
    let mut chunk = [0u8; 1024];

    while !shutdown.load(Ordering::Acquire) {
        let ready = match wait_ready(
            stream.as_raw_fd(),
            PollInterest::Readable,
            ACTIVE_POLL_SLICE,
        ) {
            Ok(r) => r,
            Err(_) => break,
        };
        if !ready.readable && !ready.hangup {
            continue;
        }

        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if pending.len().saturating_add(n) > MAX_SPEAK_NDJSON_LINE_BYTES * 2 {
                    break;
                }
                pending.extend_from_slice(&chunk[..n]);
                while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                    let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                    if line_bytes.len() <= MAX_SPEAK_NDJSON_LINE_BYTES
                        && let Ok(line_str) = std::str::from_utf8(&line_bytes)
                        && let Some(recording) = parse_control_sock_event_line(line_str)
                    {
                        shared.publish(SpeakRecordingState {
                            speak_available: true,
                            recording,
                        });
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    Ok(())
}

/// Finds the nearest existing directory ancestor of `path` to attach an `EVFILT_VNODE` watcher.
fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn ensure_dir_watcher<'a>(
    config: &SpeakWatcherConfig,
    cached: &'a mut Option<(PathBuf, DirWatcher)>,
) -> Option<(&'a PathBuf, &'a mut DirWatcher)> {
    let target_dir = config
        .speak_socket_path
        .as_deref()
        .and_then(nearest_existing_dir)
        .or_else(|| {
            config
                .owod_socket_path
                .as_deref()
                .and_then(nearest_existing_dir)
        })?;

    let needs_reopen = cached
        .as_ref()
        .is_none_or(|(watched, _)| watched != &target_dir);
    if needs_reopen {
        *cached = DirWatcher::new(&target_dir)
            .ok()
            .map(|w| (target_dir.clone(), w));
    }
    cached.as_mut().map(|(p, w)| (&*p, w))
}

fn wait_backoff_or_vnode(
    reconnect: &mut ReconnectMachine,
    config: &SpeakWatcherConfig,
    cached: &mut Option<(PathBuf, DirWatcher)>,
    shared: &SpeakWatcherShared,
    shutdown: &AtomicBool,
) {
    let delay = reconnect.on_failure();
    let deadline = Instant::now() + delay;
    shared.backoff_waits.fetch_add(1, Ordering::AcqRel);

    if let Some((_, watcher)) = ensure_dir_watcher(config, cached) {
        while matches!(watcher.wait_change(Duration::ZERO), Ok(true)) {}
    }

    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(ACTIVE_POLL_SLICE);
        if let Some((_, watcher)) = cached.as_mut() {
            match watcher.wait_change(slice) {
                Ok(true) => {
                    reconnect.on_dir_event();
                    return;
                }
                Ok(false) => {}
                Err(_) => {
                    *cached = None;
                    thread::sleep(slice);
                }
            }
        } else {
            thread::sleep(slice);
        }
    }

    if matches!(reconnect.state(), ReconnectState::WaitingBackoff { .. }) {
        reconnect.on_dir_event();
    }
}

fn wait_dormant_vnode(
    config: &SpeakWatcherConfig,
    cached: &mut Option<(PathBuf, DirWatcher)>,
    shared: &SpeakWatcherShared,
    shutdown: &AtomicBool,
) {
    let Some((watched_dir, watcher)) = ensure_dir_watcher(config, cached) else {
        thread::sleep(DORMANT_VNODE_SLICE);
        return;
    };
    let watched_dir = watched_dir.clone();

    // Drain any stale events before checking existence to avoid missing a concurrent create.
    while matches!(watcher.wait_change(Duration::ZERO), Ok(true)) {}

    shared.dormant_vnode_waits.fetch_add(1, Ordering::AcqRel);

    while !shutdown.load(Ordering::Acquire) {
        if config
            .speak_socket_path
            .as_deref()
            .is_some_and(Path::exists)
            || config.owod_socket_path.as_deref().is_some_and(Path::exists)
        {
            return;
        }
        if let Some(deeper) = config
            .speak_socket_path
            .as_deref()
            .and_then(nearest_existing_dir)
            && deeper != watched_dir
        {
            return;
        }

        match watcher.wait_change(DORMANT_VNODE_SLICE) {
            Ok(true) => return,
            Ok(false) => {}
            Err(_) => {
                *cached = None;
                return;
            }
        }
    }
}

pub(crate) fn read_bounded_ndjson_line(
    stream: &mut UnixStream,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut reader = BufReader::new(stream).take((max_bytes + 1) as u64);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "NDJSON line exceeds maximum allowed size",
        ));
    }
    Ok(Some(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    use owo_ctl::{
        CtlServerSession, CtlUnixListener, HelloSnapshot, ServerConfig, StateEntry, SummaryState,
        ThemePreset, write_frame,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> io::Result<Self> {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("s{tag}{seq}"));
            fs::create_dir_all(&dir)?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wait_for_state(
        rx: &mpsc::Receiver<SpeakRecordingState>,
        expected: SpeakRecordingState,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(state) if state == expected => return true,
                Ok(_) => continue,
                Err(_) => return false,
            }
        }
    }

    #[test]
    fn owod_recording_state_derivation_table() {
        let make = |meeting: Option<bool>, dictating: Option<bool>| {
            let mut m = Map::new();
            if let Some(v) = meeting {
                m.insert("meeting_active".to_owned(), Value::Bool(v));
            }
            if let Some(v) = dictating {
                m.insert("dictating".to_owned(), Value::Bool(v));
            }
            m
        };

        assert!(!derive_owod_recording(None, false));
        assert!(!derive_owod_recording(None, true));
        assert!(!derive_owod_recording(
            Some(&make(Some(false), Some(false))),
            false
        ));
        assert!(derive_owod_recording(
            Some(&make(Some(true), Some(false))),
            false
        ));
        assert!(derive_owod_recording(
            Some(&make(Some(false), Some(true))),
            false
        ));
        assert!(derive_owod_recording(
            Some(&make(Some(true), Some(true))),
            false
        ));
        // `removed: true` ALWAYS clears recording to false, even if payload flags were true.
        assert!(!derive_owod_recording(
            Some(&make(Some(true), Some(true))),
            true
        ));
    }

    #[test]
    fn control_sock_ndjson_event_parser_table() {
        for active_state in [
            "meeting",
            "listening",
            "processing",
            "transcribing",
            "command_mode",
        ] {
            let line = json!({
                "ok": true,
                "data": {
                    "kind": "state_changed",
                    "timestamp_unix_ms": 1700000000000u64,
                    "state": {
                        "live_state": active_state,
                        "active_profile": "zoom"
                    }
                }
            })
            .to_string();
            assert_eq!(
                parse_control_sock_event_line(&line),
                Some(true),
                "expected active for live_state={active_state}"
            );
        }

        for idle_state in ["idle", "ready", "stopped", "paused", "error"] {
            let line = json!({
                "ok": true,
                "data": {
                    "kind": "state_changed",
                    "timestamp_unix_ms": 1700000000001u64,
                    "state": { "live_state": idle_state }
                }
            })
            .to_string();
            assert_eq!(
                parse_control_sock_event_line(&line),
                Some(false),
                "expected idle for live_state={idle_state}"
            );
        }

        let start_meeting = json!({
            "ok": true,
            "data": {
                "kind": "meeting_state_changed",
                "timestamp_unix_ms": 1700000000002u64,
                "active": true,
                "record_id": "rec_secret_123"
            }
        })
        .to_string();
        assert_eq!(parse_control_sock_event_line(&start_meeting), Some(true));

        let stop_meeting = json!({
            "ok": true,
            "data": {
                "kind": "meeting_state_changed",
                "timestamp_unix_ms": 1700000000003u64,
                "active": false,
                "record_id": "rec_secret_123"
            }
        })
        .to_string();
        assert_eq!(parse_control_sock_event_line(&stop_meeting), Some(false));

        let committed = json!({
            "ok": true,
            "data": {
                "kind": "dictation_committed",
                "timestamp_unix_ms": 1700000000004u64,
                "record_id": "rec_secret_999",
                "transcript": "TOP SECRET"
            }
        })
        .to_string();
        assert_eq!(parse_control_sock_event_line(&committed), None);
        assert_eq!(
            parse_control_sock_event_line("{\"ok\":false,\"error\":{}}"),
            None
        );
        assert_eq!(parse_control_sock_event_line("not json"), None);
    }

    #[test]
    fn wire_payload_sanitizer_emits_only_recording_status_boolean() -> Result<(), serde_json::Error>
    {
        for flag in [true, false] {
            let raw = RecordingStatusWire::new(flag).to_json_string()?;
            let parsed: Value = serde_json::from_str(&raw)?;
            let obj = parsed.as_object();
            assert!(obj.is_some());
            if let Some(map) = obj {
                assert_eq!(
                    map.len(),
                    2,
                    "must contain only 'type' and 'recording': {raw}"
                );
                assert_eq!(
                    map.get("type").and_then(Value::as_str),
                    Some("recording_status")
                );
                assert_eq!(map.get("recording").and_then(Value::as_bool), Some(flag));
            }
            assert!(!raw.contains("transcript"));
            assert!(!raw.contains("record_id"));
            assert!(!raw.contains("speaker"));
            assert!(!raw.contains("source"));
        }
        Ok(())
    }

    #[test]
    fn mock_owod_sock_state_watch_transitions_and_single_slot_fanout()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("owod")?;
        let owod_sock = dir.path().join("owod.sock");

        let listener = CtlUnixListener::bind(&owod_sock)?;
        let server_done = Arc::new(AtomicBool::new(false));
        let server_done_bg = Arc::clone(&server_done);

        let server = thread::spawn(move || {
            let Ok((stream, peer)) = listener.accept_verified() else {
                return;
            };
            let cfg = ServerConfig::default();
            let mut session = CtlServerSession::new(stream, peer);
            let snapshot = HelloSnapshot {
                theme_preset: ThemePreset::OwoBrass,
                config_rev: 0,
            };
            if session
                .accept_hello(&cfg, "ses_000000000000000000000001".to_owned(), snapshot)
                .is_err()
            {
                return;
            }
            let max_frame = session.max_frame_bytes();
            let mut stream = session.into_inner();

            let Ok(Envelope::Req { id, method, params }) = read_frame(&mut stream, max_frame)
            else {
                return;
            };
            assert_eq!(method, "state.watch");
            assert_eq!(
                params.get("service_id").and_then(Value::as_str),
                Some("speak")
            );
            assert_eq!(params.get("key").and_then(Value::as_str), Some("runtime"));

            let mut initial_payload = Map::new();
            initial_payload.insert("meeting_active".to_owned(), Value::Bool(false));
            initial_payload.insert("dictating".to_owned(), Value::Bool(false));
            let watch_res = StateWatchResult {
                subscribed: true,
                snapshot: vec![StateEntry {
                    service_id: "speak".to_owned(),
                    key: "runtime".to_owned(),
                    summary_state: Some(SummaryState::Idle),
                    payload: initial_payload,
                    updated_at_unix_ms: 1,
                }],
            };
            let Ok(res_map) = ctl_to_map(&watch_res) else {
                return;
            };
            let _ = write_frame(
                &mut stream,
                &Envelope::ResOk {
                    id,
                    result: res_map,
                },
                max_frame,
            );

            let deltas = [
                (true, false, false),
                (false, true, false),
                (false, false, false),
                (true, true, true),
            ];
            for (idx, (meeting, dictating, removed)) in deltas.into_iter().enumerate() {
                thread::sleep(Duration::from_millis(30));
                let mut payload = Map::new();
                payload.insert("meeting_active".to_owned(), Value::Bool(meeting));
                payload.insert("dictating".to_owned(), Value::Bool(dictating));
                let delta = StateDeltaParams {
                    service_id: "speak".to_owned(),
                    key: "runtime".to_owned(),
                    removed,
                    summary_state: Some(SummaryState::Idle),
                    payload: Some(payload),
                    updated_at_unix_ms: 10 + idx as u64,
                };
                if let Ok(map) = ctl_to_map(&delta) {
                    let _ = write_frame(
                        &mut stream,
                        &Envelope::Notify {
                            method: "state.delta".to_owned(),
                            seq: Some(idx as u64 + 1),
                            ts_ms: Some(10 + idx as u64),
                            params: map,
                        },
                        max_frame,
                    );
                }
            }

            while !server_done_bg.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(10));
            }
        });

        let watcher = SpeakWatcher::start(SpeakWatcherConfig::new(Some(owod_sock), None))?;
        let rx1 = watcher.subscribe();
        let rx2 = watcher.subscribe();

        assert!(wait_for_state(
            &rx1,
            SpeakRecordingState {
                speak_available: true,
                recording: true,
            },
            Duration::from_secs(3),
        ));
        assert!(wait_for_state(
            &rx2,
            SpeakRecordingState {
                speak_available: true,
                recording: true,
            },
            Duration::from_secs(3),
        ));
        assert!(wait_for_state(
            &rx1,
            SpeakRecordingState {
                speak_available: false,
                recording: false,
            },
            Duration::from_secs(3),
        ));

        assert_eq!(watcher.connections_opened(), 1);

        server_done.store(true, Ordering::Release);
        watcher.stop();
        let _ = server.join();
        Ok(())
    }

    #[test]
    fn mock_pillar1_control_sock_fallback_and_dormant_vnode_wake()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("p1")?;
        let missing_owod = dir.path().join("owod.sock");
        let speak_dir = dir.path().join("s");
        let speak_sock = speak_dir.join("c.s");

        let watcher = SpeakWatcher::start(SpeakWatcherConfig::new(
            Some(missing_owod),
            Some(speak_sock),
        ))?;
        let rx = watcher.subscribe();

        thread::sleep(Duration::from_millis(120));
        assert_eq!(watcher.connections_opened(), 0);
        assert!(
            watcher.dormant_vnode_waits() >= 1 && watcher.dormant_vnode_waits() <= 5,
            "expected dormant kqueue wait without busy-spin, got {}",
            watcher.dormant_vnode_waits()
        );

        let staging_dir = dir.path().join("t");
        fs::create_dir_all(&staging_dir)?;
        fs::set_permissions(&staging_dir, fs::Permissions::from_mode(0o700))?;
        let staging_sock = staging_dir.join("c.s");
        let listener = UnixListener::bind(&staging_sock)?;
        fs::set_permissions(&staging_sock, fs::Permissions::from_mode(0o600))?;
        fs::rename(&staging_dir, &speak_dir)?;

        let server_done = Arc::new(AtomicBool::new(false));
        let server_done_bg = Arc::clone(&server_done);
        let server = thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let Ok(Some(req_line)) =
                read_bounded_ndjson_line(&mut stream, MAX_SPEAK_NDJSON_LINE_BYTES)
            else {
                return;
            };
            assert_eq!(req_line.trim(), "{\"op\":\"watch_events\"}");

            let frames = [
                json!({
                    "ok": true,
                    "data": {
                        "kind": "state_changed",
                        "timestamp_unix_ms": 0,
                        "state": { "live_state": "idle" }
                    }
                }),
                json!({
                    "ok": true,
                    "data": {
                        "kind": "state_changed",
                        "timestamp_unix_ms": 1,
                        "state": { "live_state": "transcribing" }
                    }
                }),
                json!({
                    "ok": true,
                    "data": {
                        "kind": "meeting_state_changed",
                        "timestamp_unix_ms": 2,
                        "active": false,
                        "record_id": "rec_should_never_leak"
                    }
                }),
                json!({
                    "ok": true,
                    "data": {
                        "kind": "meeting_state_changed",
                        "timestamp_unix_ms": 3,
                        "active": true,
                        "record_id": "rec_should_never_leak"
                    }
                }),
            ];
            for frame in frames {
                let mut line = frame.to_string();
                line.push('\n');
                if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            while !server_done_bg.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(10));
            }
        });

        assert!(wait_for_state(
            &rx,
            SpeakRecordingState {
                speak_available: true,
                recording: true,
            },
            Duration::from_secs(3),
        ));
        assert!(wait_for_state(
            &rx,
            SpeakRecordingState {
                speak_available: true,
                recording: false,
            },
            Duration::from_secs(3),
        ));
        assert!(wait_for_state(
            &rx,
            SpeakRecordingState {
                speak_available: true,
                recording: true,
            },
            Duration::from_secs(3),
        ));
        assert_eq!(watcher.connections_opened(), 1);

        server_done.store(true, Ordering::Release);
        watcher.stop();
        let _ = server.join();
        Ok(())
    }

    #[test]
    fn stale_speak_socket_backs_off_without_busy_spin() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("st")?;
        let stale_sock = dir.path().join("c.s");
        {
            let _listener = UnixListener::bind(&stale_sock)?;
            fs::set_permissions(&stale_sock, fs::Permissions::from_mode(0o600))?;
            // Dropping listener leaves a stale socket file on disk (ECONNREFUSED).
        }

        let watcher = SpeakWatcher::start(SpeakWatcherConfig::new(None, Some(stale_sock)))?;
        thread::sleep(Duration::from_millis(200));
        let waits = watcher.backoff_waits();
        assert!(
            (1..=5).contains(&waits),
            "stale socket must back off via ReconnectMachine without busy-spinning, got {waits} waits"
        );
        assert_eq!(watcher.connections_opened(), 0);
        watcher.stop();
        Ok(())
    }

    #[test]
    fn host_bridge_dispatches_via_owod_and_falls_back_to_control_sock()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("br")?;
        let owod_sock = dir.path().join("o.s");
        let speak_sock = dir.path().join("s.s");

        // 1. Primary path: owod.sock command.invoke (works even when speak_socket_path is None)
        let owod_listener = CtlUnixListener::bind(&owod_sock)?;
        let owod_server = thread::spawn(move || {
            let Ok((stream, peer)) = owod_listener.accept_verified() else {
                return;
            };
            let cfg = ServerConfig::default();
            let mut session = CtlServerSession::new(stream, peer);
            let snapshot = HelloSnapshot {
                theme_preset: ThemePreset::OwoBrass,
                config_rev: 0,
            };
            if session
                .accept_hello(&cfg, "ses_000000000000000000000002".to_owned(), snapshot)
                .is_err()
            {
                return;
            }
            let max_frame = session.max_frame_bytes();
            let mut stream = session.into_inner();
            let Ok(Envelope::Req { id, method, params }) = read_frame(&mut stream, max_frame)
            else {
                return;
            };
            assert_eq!(method, "command.invoke");
            assert_eq!(
                params.get("command").and_then(Value::as_str),
                Some("speak.meeting_start")
            );
            let mut result = Map::new();
            result.insert(
                "command".to_owned(),
                Value::String("speak.meeting_start".to_owned()),
            );
            result.insert("service_id".to_owned(), Value::String("speak".to_owned()));
            result.insert("output".to_owned(), json!({ "active": true }));
            let _ = write_frame(&mut stream, &Envelope::ResOk { id, result }, max_frame);
        });

        let res = invoke_speak_meeting(
            SpeakMeetingAction::Start,
            Some(&owod_sock),
            None,
            &PeerAuthPolicy::default(),
        )?;
        assert_eq!(res.transport, SpeakBridgeTransport::Owod);
        assert_eq!(res.active, Some(true));
        let _ = owod_server.join();

        // 2. Pillar 1 fallback: speak/control.sock when owod.sock is absent
        let _ = fs::remove_file(&owod_sock);
        let speak_listener = UnixListener::bind(&speak_sock)?;
        fs::set_permissions(&speak_sock, fs::Permissions::from_mode(0o600))?;
        let speak_server = thread::spawn(move || {
            let Ok((mut stream, _)) = speak_listener.accept() else {
                return;
            };
            let Ok(Some(line)) = read_bounded_ndjson_line(&mut stream, MAX_SPEAK_NDJSON_LINE_BYTES)
            else {
                return;
            };
            let parsed: Result<Value, _> = serde_json::from_str(&line);
            assert!(parsed.is_ok());
            if let Ok(val) = parsed {
                assert_eq!(
                    val.get("op").and_then(Value::as_str),
                    Some("command.invoke")
                );
                assert_eq!(
                    val.get("command").and_then(Value::as_str),
                    Some("speak.meeting_stop")
                );
            }
            let reply = "{\"ok\":true,\"data\":{\"active\":false,\"elapsed_secs\":42}}\n";
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        });

        let res = invoke_speak_meeting(
            SpeakMeetingAction::Stop,
            Some(&owod_sock),
            Some(&speak_sock),
            &PeerAuthPolicy::default(),
        )?;
        assert_eq!(res.transport, SpeakBridgeTransport::ControlSock);
        assert_eq!(res.active, Some(false));
        let _ = speak_server.join();
        Ok(())
    }
}
