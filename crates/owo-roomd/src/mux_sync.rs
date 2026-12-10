//! Live `OwO Mux` session synchronization (`register_external_app_session`,
//! `set_session_status`, `release_external_app_session`) over `mux/control.sock`.
//!
//! Security & interoperability invariants:
//! - Registers rooms with `{ "title": ..., "surface": "room" }` and strictly omits
//!   `pid`, `bundle_id`, and `app_name` (per `owo-mux` `ExternalAppTarget` mutual-exclusion).
//! - Rejects symlinked, non-socket, or non-`0600` sockets and enforces `getpeereid()` +
//!   `LOCAL_PEERTOKEN` peer verification before transmitting any JSON-RPC frame.
//! - Degrades to a silent no-op whenever `OwO Mux` is absent or unreachable.
//! - Gracefully downgrades `set_session_status` to subtitle-only updates on JSON-RPC
//!   `InvalidParams` (`-32602`) when talking to an older `OwO Mux` without `"indicator"`.
//! - Releases registered sessions cleanly on room stop and on `SIGTERM` daemon shutdown.

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use owo_ctl::{PeerAuthPolicy, set_nosigpipe, verify_peer_with_policy};
use owo_room_core::REQUIRE_VISIBLE_REC_INDICATOR;
use serde_json::{Map, Value, json};

use crate::room_state::{MuxStatusUpdate, RoomMuxSignals, derive_mux_update};
use crate::speak_watcher::read_bounded_ndjson_line;

/// Canonical `OwO Mux` `owo ui` surface identifier for `OwO Room`.
pub const MUX_SURFACE_ROOM: &str = "room";

/// Environment variable overriding the default `OwO Mux` control socket path.
pub const MUX_SOCKET_ENV_VAR: &str = "OWO_ROOM_MUX_SOCKET";

/// Relative path under `$HOME` for `OwO Mux`'s `0600` Unix control socket.
pub const DEFAULT_MUX_CONTROL_SOCKET_RELATIVE_PATH: &str =
    "Library/Application Support/owo/mux/control.sock";

/// Standard JSON-RPC 2.0 `InvalidParams` error code returned by `owo-mux` for unknown parameters.
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// Maximum byte length accepted for a single `mux/control.sock` JSON-RPC response line (`64 KiB`).
const MAX_MUX_RESPONSE_BYTES: usize = 64 * 1024;

/// Bounded local `AF_UNIX` I/O timeout so a wedged `OwO Mux` socket never stalls kill-switches.
pub const DEFAULT_MUX_IO_TIMEOUT: Duration = Duration::from_millis(500);

/// Resolves the `OwO Mux` control socket path (`OWO_ROOM_MUX_SOCKET` override, else
/// `~/Library/Application Support/owo/mux/control.sock`).
#[must_use]
pub fn default_mux_control_socket_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(MUX_SOCKET_ENV_VAR)
        && !override_path.is_empty()
    {
        return Some(PathBuf::from(override_path));
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(DEFAULT_MUX_CONTROL_SOCKET_RELATIVE_PATH))
}

/// Configuration for [`MuxSyncHandle`].
#[derive(Debug, Clone)]
pub struct MuxSyncConfig {
    /// Target `OwO Mux` Unix control socket path (`None` disables Mux sync as a silent no-op).
    pub mux_socket_path: Option<PathBuf>,
    /// Kernel peer authentication policy enforced on `mux/control.sock`.
    pub peer_policy: PeerAuthPolicy,
    /// Per-RPC read/write timeout on `mux/control.sock`.
    pub io_timeout: Duration,
}

impl MuxSyncConfig {
    /// Creates a [`MuxSyncConfig`] targeting `mux_socket_path` with fail-closed defaults.
    #[must_use]
    pub fn new(mux_socket_path: Option<PathBuf>) -> Self {
        Self {
            mux_socket_path,
            peer_policy: PeerAuthPolicy::default(),
            io_timeout: DEFAULT_MUX_IO_TIMEOUT,
        }
    }
}

/// Sanitizes a room title for `register_external_app_session` (strips control chars, guarantees non-empty).
#[must_use]
pub fn format_room_session_title(room_id: &str) -> String {
    let clean: String = room_id.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "OwO Room".to_owned()
    } else {
        format!("OwO Room · {trimmed}")
    }
}

fn ctl_call_request(id: i64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "ctl/call",
        "params": {
            "name": name,
            "arguments": arguments,
        }
    })
}

/// Builds a JSON-RPC 2.0 `ctl/call` request for `register_external_app_session`.
///
/// Strictly emits `{ "title": ..., "surface": "room" }` and omits `pid`, `bundle_id`, and
/// `app_name` per `owo-mux` `ExternalAppTarget` mutual-exclusion rules.
#[must_use]
pub fn build_register_request(id: i64, title: &str) -> Value {
    ctl_call_request(
        id,
        "register_external_app_session",
        json!({
            "title": title,
            "surface": MUX_SURFACE_ROOM,
        }),
    )
}

/// Builds a JSON-RPC 2.0 `ctl/call` request for `set_session_status`.
///
/// Includes `"indicator"` only when `include_indicator` is `true`; omits it after a
/// capability downgrade against an older `OwO Mux` server.
#[must_use]
pub fn build_set_status_request(
    id: i64,
    session_id: &Value,
    update: MuxStatusUpdate,
    include_indicator: bool,
) -> Value {
    const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
    let mut args = Map::new();
    args.insert("session_id".to_owned(), session_id.clone());
    args.insert(
        "status".to_owned(),
        Value::String(update.status.as_str().to_owned()),
    );
    args.insert(
        "subtitle".to_owned(),
        Value::String(update.subtitle.to_owned()),
    );
    if include_indicator {
        args.insert(
            "indicator".to_owned(),
            Value::String(update.indicator.as_str().to_owned()),
        );
    }
    ctl_call_request(id, "set_session_status", Value::Object(args))
}

/// Builds a JSON-RPC 2.0 `ctl/call` request for `release_external_app_session`.
#[must_use]
pub fn build_release_request(id: i64, session_id: &Value) -> Value {
    ctl_call_request(
        id,
        "release_external_app_session",
        json!({ "session_id": session_id }),
    )
}

#[derive(Debug)]
enum MuxRpcError {
    InvalidParams,
    Failed,
}

#[derive(Debug)]
struct MuxSessionState {
    session_id: Option<Value>,
    indicator_supported: bool,
    last_sent: Option<MuxStatusUpdate>,
    last_seq: u64,
}

impl Default for MuxSessionState {
    fn default() -> Self {
        Self {
            session_id: None,
            indicator_supported: true,
            last_sent: None,
            last_seq: 0,
        }
    }
}

struct MuxSyncInner {
    config: MuxSyncConfig,
    state: Mutex<MuxSessionState>,
    next_id: AtomicI64,
}

/// Thread-safe handle synchronizing live `owo-roomd` room sessions with `OwO Mux`.
///
/// All operations degrade to silent no-ops when `OwO Mux` is absent or unreachable.
#[derive(Clone)]
pub struct MuxSyncHandle {
    inner: Arc<MuxSyncInner>,
}

impl MuxSyncHandle {
    /// Creates a new [`MuxSyncHandle`] with the given [`MuxSyncConfig`].
    #[must_use]
    pub fn new(config: MuxSyncConfig) -> Self {
        Self {
            inner: Arc::new(MuxSyncInner {
                config,
                state: Mutex::new(MuxSessionState::default()),
                next_id: AtomicI64::new(1),
            }),
        }
    }

    /// Creates a disabled [`MuxSyncHandle`] whose methods are always silent no-ops.
    #[must_use]
    pub fn disabled() -> Self {
        Self::new(MuxSyncConfig::new(None))
    }

    /// Returns `true` when this handle is configured with a target `OwO Mux` control socket path.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.config.mux_socket_path.is_some()
    }

    /// Returns `true` when an `OwO Mux` external app session is currently registered.
    #[must_use]
    pub fn is_registered(&self) -> bool {
        self.lock_state().session_id.is_some()
    }

    /// Returns `true` when `set_session_status` has downgraded to subtitle-only updates
    /// for the current session after receiving `InvalidParams` for `"indicator"`.
    #[must_use]
    pub fn is_indicator_downgraded(&self) -> bool {
        !self.lock_state().indicator_supported
    }

    /// Registers a room session with `OwO Mux` on room start and pushes its initial derived status.
    ///
    /// If a previous session was still registered, releases it first. Silent no-op if `OwO Mux`
    /// is absent or unreachable.
    pub fn on_room_started(&self, room_id: &str, initial_signals: RoomMuxSignals) {
        self.on_room_started_inner(None, room_id, initial_signals);
    }

    /// Sequenced variant of [`Self::on_room_started`] ignoring stale out-of-order transitions.
    pub(crate) fn on_room_started_at(
        &self,
        seq: u64,
        room_id: &str,
        initial_signals: RoomMuxSignals,
    ) {
        self.on_room_started_inner(Some(seq), room_id, initial_signals);
    }

    fn on_room_started_inner(
        &self,
        seq: Option<u64>,
        room_id: &str,
        initial_signals: RoomMuxSignals,
    ) {
        let Some(socket_path) = self.inner.config.mux_socket_path.as_deref() else {
            return;
        };
        let mut guard = self.lock_state();
        if let Some(s) = seq {
            if s < guard.last_seq {
                return;
            }
            guard.last_seq = s;
        }

        // Clean up any stale prior session before registering the new room.
        self.release_locked(socket_path, &mut guard);

        let title = format_room_session_title(room_id);
        let reg_id = self.next_rpc_id();
        let reg_req = build_register_request(reg_id, &title);
        let Ok(result) = self.send_rpc(socket_path, reg_id, &reg_req) else {
            return;
        };

        let Some(session_id) = extract_session_id(&result) else {
            return;
        };

        guard.session_id = Some(session_id);
        guard.indicator_supported = true;
        guard.last_sent = None;

        // Immediately sync initial status (e.g. if OwO Speak is already recording on room start).
        let update = derive_mux_update(&initial_signals);
        self.push_status_locked(socket_path, &mut guard, update);
    }

    /// Pushes a derived `set_session_status` update whenever status or recording state changes.
    ///
    /// Deduplicates unchanged updates, downgrades to subtitle-only on `-32602` (`InvalidParams`),
    /// and silently no-ops if no session is registered or `OwO Mux` is unreachable.
    pub fn sync_state(&self, signals: RoomMuxSignals) {
        self.sync_state_inner(None, signals);
    }

    /// Sequenced variant of [`Self::sync_state`] ignoring stale out-of-order transitions.
    pub(crate) fn sync_state_at(&self, seq: u64, signals: RoomMuxSignals) {
        self.sync_state_inner(Some(seq), signals);
    }

    fn sync_state_inner(&self, seq: Option<u64>, signals: RoomMuxSignals) {
        let Some(socket_path) = self.inner.config.mux_socket_path.as_deref() else {
            return;
        };
        let mut guard = self.lock_state();
        if let Some(s) = seq {
            if s < guard.last_seq {
                return;
            }
            guard.last_seq = s;
        }
        if guard.session_id.is_none() {
            return;
        }
        let update = derive_mux_update(&signals);
        if guard.last_sent == Some(update) {
            return;
        }
        self.push_status_locked(socket_path, &mut guard, update);
    }

    /// Releases the currently registered `OwO Mux` session via `release_external_app_session`.
    ///
    /// Idempotent silent no-op if no session is registered or `OwO Mux` is absent.
    pub fn on_room_stopped(&self) {
        self.on_room_stopped_inner(None);
    }

    /// Sequenced variant of [`Self::on_room_stopped`] ignoring stale out-of-order transitions.
    pub(crate) fn on_room_stopped_at(&self, seq: u64) {
        self.on_room_stopped_inner(Some(seq));
    }

    fn on_room_stopped_inner(&self, seq: Option<u64>) {
        let Some(socket_path) = self.inner.config.mux_socket_path.as_deref() else {
            return;
        };
        let mut guard = self.lock_state();
        if let Some(s) = seq {
            if s < guard.last_seq {
                return;
            }
            guard.last_seq = s;
        }
        self.release_locked(socket_path, &mut guard);
    }

    fn release_locked(&self, socket_path: &Path, guard: &mut MuxSessionState) {
        let Some(session_id) = guard.session_id.take() else {
            return;
        };
        guard.last_sent = None;
        guard.indicator_supported = true;

        let req_id = self.next_rpc_id();
        let req = build_release_request(req_id, &session_id);
        let _ = self.send_rpc(socket_path, req_id, &req);
    }

    fn push_status_locked(
        &self,
        socket_path: &Path,
        guard: &mut MuxSessionState,
        update: MuxStatusUpdate,
    ) {
        let Some(session_id) = guard.session_id.clone() else {
            return;
        };
        let include_indicator = guard.indicator_supported;
        let req_id = self.next_rpc_id();
        let req = build_set_status_request(req_id, &session_id, update, include_indicator);

        match self.send_rpc(socket_path, req_id, &req) {
            Ok(_) => {
                guard.last_sent = Some(update);
            }
            Err(MuxRpcError::InvalidParams) if include_indicator => {
                // Older OwO Mux without `indicator`: retry subtitle-only immediately and latch
                // the session downgrade only once the fallback retry succeeds.
                let retry_id = self.next_rpc_id();
                let retry_req = build_set_status_request(retry_id, &session_id, update, false);
                if self.send_rpc(socket_path, retry_id, &retry_req).is_ok() {
                    guard.indicator_supported = false;
                    guard.last_sent = Some(update);
                }
            }
            Err(MuxRpcError::InvalidParams | MuxRpcError::Failed) => {
                // Silent no-op: never fail or spam errors when Mux is absent/unreachable.
            }
        }
    }

    fn send_rpc(
        &self,
        socket_path: &Path,
        expected_id: i64,
        request: &Value,
    ) -> Result<Value, MuxRpcError> {
        let mut stream = connect_verified_mux_socket(
            socket_path,
            &self.inner.config.peer_policy,
            self.inner.config.io_timeout,
        )?;
        let mut wire = serde_json::to_vec(request).map_err(|_| MuxRpcError::Failed)?;
        wire.push(b'\n');
        stream
            .write_all(&wire)
            .and_then(|()| stream.flush())
            .map_err(|_| MuxRpcError::Failed)?;

        let line = read_bounded_ndjson_line(&mut stream, MAX_MUX_RESPONSE_BYTES)
            .map_err(|_| MuxRpcError::Failed)?
            .ok_or(MuxRpcError::Failed)?;

        parse_jsonrpc_response(&line, expected_id)
    }

    fn next_rpc_id(&self) -> i64 {
        self.inner.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, MuxSessionState> {
        match self.inner.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

fn extract_session_id(result: &Value) -> Option<Value> {
    let val = result.as_object()?.get("session_id")?;
    match val {
        Value::Number(num) if num.as_i64().is_some_and(|n| n > 0) => Some(val.clone()),
        Value::String(s) if !s.trim().is_empty() => Some(val.clone()),
        _ => None,
    }
}

fn parse_jsonrpc_response(line: &str, expected_id: i64) -> Result<Value, MuxRpcError> {
    let parsed: Value = serde_json::from_str(line.trim()).map_err(|_| MuxRpcError::Failed)?;
    let obj = parsed.as_object().ok_or(MuxRpcError::Failed)?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(MuxRpcError::Failed);
    }
    if obj.get("id").and_then(Value::as_i64) != Some(expected_id) {
        return Err(MuxRpcError::Failed);
    }
    if let Some(err_val) = obj.get("error")
        && !err_val.is_null()
    {
        let code = err_val
            .as_object()
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64)
            .ok_or(MuxRpcError::Failed)?;
        return if code == JSONRPC_INVALID_PARAMS {
            Err(MuxRpcError::InvalidParams)
        } else {
            Err(MuxRpcError::Failed)
        };
    }
    obj.get("result").cloned().ok_or(MuxRpcError::Failed)
}

fn connect_verified_mux_socket(
    socket_path: &Path,
    peer_policy: &PeerAuthPolicy,
    timeout: Duration,
) -> Result<UnixStream, MuxRpcError> {
    let meta = fs::symlink_metadata(socket_path).map_err(|_| MuxRpcError::Failed)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err(MuxRpcError::Failed);
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(MuxRpcError::Failed);
    }

    let stream = UnixStream::connect(socket_path).map_err(|_| MuxRpcError::Failed)?;
    set_nosigpipe(stream.as_raw_fd()).map_err(|_| MuxRpcError::Failed)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| MuxRpcError::Failed)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| MuxRpcError::Failed)?;
    verify_peer_with_policy(stream.as_raw_fd(), peer_policy).map_err(|_| MuxRpcError::Failed)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room_state::{MuxSessionIndicator, MuxSessionStatus, REC_SUBTITLE};

    #[test]
    fn register_request_emits_surface_room_and_omits_native_app_fields() -> Result<(), String> {
        let req = build_register_request(7, "OwO Room · rm_abc");
        let args = req
            .pointer("/params/arguments")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing params.arguments".to_owned())?;
        assert_eq!(
            req.pointer("/params/name").and_then(Value::as_str),
            Some("register_external_app_session")
        );
        assert_eq!(
            args.get("title").and_then(Value::as_str),
            Some("OwO Room · rm_abc")
        );
        assert_eq!(args.get("surface").and_then(Value::as_str), Some("room"));
        assert!(!args.contains_key("pid"));
        assert!(!args.contains_key("bundle_id"));
        assert!(!args.contains_key("app_name"));
        assert_eq!(args.len(), 2);
        Ok(())
    }

    #[test]
    fn set_status_request_includes_or_omits_indicator() -> Result<(), String> {
        let update = MuxStatusUpdate {
            status: MuxSessionStatus::Running,
            subtitle: REC_SUBTITLE,
            indicator: MuxSessionIndicator::Recording,
        };
        let with_ind = build_set_status_request(2, &json!(42), update, true);
        let args_with = with_ind
            .pointer("/params/arguments")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing arguments".to_owned())?;
        assert_eq!(args_with.get("session_id"), Some(&json!(42)));
        assert_eq!(
            args_with.get("status").and_then(Value::as_str),
            Some("running")
        );
        assert_eq!(
            args_with.get("subtitle").and_then(Value::as_str),
            Some(REC_SUBTITLE)
        );
        assert_eq!(
            args_with.get("indicator").and_then(Value::as_str),
            Some("recording")
        );

        let without_ind = build_set_status_request(3, &json!(42), update, false);
        let args_without = without_ind
            .pointer("/params/arguments")
            .and_then(Value::as_object)
            .ok_or_else(|| "missing arguments".to_owned())?;
        assert_eq!(
            args_without.get("subtitle").and_then(Value::as_str),
            Some(REC_SUBTITLE)
        );
        assert!(!args_without.contains_key("indicator"));
        Ok(())
    }

    #[test]
    fn parse_jsonrpc_response_rejects_malformed_non_object_error_field() {
        let bad = r#"{"jsonrpc":"2.0","id":1,"error":"boom","result":{"ok":true}}"#;
        assert!(matches!(
            parse_jsonrpc_response(bad, 1),
            Err(MuxRpcError::Failed)
        ));
    }

    #[test]
    fn format_room_session_title_strips_control_chars() {
        assert_eq!(format_room_session_title("rm_123"), "OwO Room · rm_123");
        assert_eq!(format_room_session_title("\n\t "), "OwO Room");
        assert_eq!(format_room_session_title("ab\x07cd"), "OwO Room · abcd");
    }

    #[test]
    fn absent_mux_socket_is_silent_noop() {
        let missing = PathBuf::from("/nonexistent-owo-mux-dir-99999/control.sock");
        let sync = MuxSyncHandle::new(MuxSyncConfig::new(Some(missing)));
        sync.on_room_started(
            "rm_missing",
            RoomMuxSignals {
                room_active: true,
                ..RoomMuxSignals::default()
            },
        );
        assert!(!sync.is_registered());
        sync.sync_state(RoomMuxSignals {
            room_active: true,
            recording_active: true,
            ..RoomMuxSignals::default()
        });
        sync.on_room_stopped();
        assert!(!sync.is_registered());
    }
}
