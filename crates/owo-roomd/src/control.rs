//! Hardened `0600` `AF_UNIX` `control.sock` server speaking `owo-ctl`, protected by an
//! exclusive `flock` lockfile, macOS `getpeereid()` + `LOCAL_PEERPID` + `LOCAL_PEERTOKEN`
//! peer authentication, and `256 KiB` / depth-`64` framing limits.

use std::ffi::CString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use owo_ctl::{
    AuditToken, CAPABILITY_LIFECYCLE, CtlError, CtlServerSession, CtlUnixListener, Envelope,
    ErrorCode, ErrorObject, HANDSHAKE_TIMEOUT_MS, HelloSnapshot, MAX_FRAME_BYTES, MAX_JSON_DEPTH,
    PeerAuthPolicy, PollInterest, ServerConfig, ThemePreset, VerifiedPeer, check_json_depth,
    read_frame, set_nosigpipe, validate_audit_token_fields, validate_frame_len,
    verify_peer_with_policy, wait_ready, write_frame,
};
use owo_room_core::version;
use serde_json::{Map, Value};
use thiserror::Error;

/// Canonical `launchd` `Sockets` dictionary key in `dev.constdecimalserrno.owo-roomd.plist`.
pub const LAUNCHD_CONTROL_SOCKET_NAME: &str = "OwoRoomControlSocket";

/// Maximum control-plane frame size (`256 KiB`).
pub const MAX_CONTROL_FRAME_BYTES: usize = MAX_FRAME_BYTES;

/// Maximum JSON nesting depth allowed on `control.sock` (`64`).
pub const MAX_CONTROL_JSON_DEPTH: usize = MAX_JSON_DEPTH;

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by the `control.sock` listener and session handler.
#[derive(Debug, Error)]
pub enum ControlError {
    /// Underlying `owo-ctl` transport, peer-auth, or framing error.
    #[error(transparent)]
    Ctl(#[from] CtlError),

    /// `launch_activate_socket` failed when running under `--launchd`.
    #[error("launchd socket activation failed for '{name}': {reason}")]
    LaunchdActivation { name: String, reason: String },

    /// Underlying OS I/O error.
    #[error("control socket I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Request handler implemented by [`crate::service::RoomService`] for `control.sock` peers.
pub trait ControlHandler: Send + Sync {
    /// Handles a post-`hello` `owo-ctl` request frame and returns either a result object or
    /// a structured [`ErrorObject`].
    fn handle_request(
        &self,
        peer: &VerifiedPeer,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Map<String, Value>, ErrorObject>;

    /// Optional hook invoked strictly after a successful response frame has been written and
    /// flushed to the peer socket (used to enforce ACK-before-exit on `lifecycle.quit`).
    fn after_response_flushed(&self, _method: &str) {}
}

/// Hardened `AF_UNIX` listener for `control.sock`, either bound directly (with `0600` mode,
/// exclusive `flock` lockfile, and automatic unlink on drop) or adopted from `launchd`.
pub enum ControlListener {
    /// Directly bound socket owned by `owo-roomd` (unlinked on drop; holds exclusive `flock`).
    Owned(CtlUnixListener),
    /// Socket descriptor handed over by `launchd` via `launch_activate_socket` (never unlinked).
    Launchd {
        listener: UnixListener,
        policy: PeerAuthPolicy,
    },
}

impl ControlListener {
    /// Binds a `0600` `AF_UNIX` socket at `path` inside a verified `0700` directory with an
    /// exclusive `flock` lockfile and default fail-closed peer authentication.
    pub fn bind(path: &Path) -> Result<Self, ControlError> {
        Self::bind_with_policy(path, PeerAuthPolicy::default())
    }

    /// Binds a `0600` `AF_UNIX` socket at `path` with an explicit [`PeerAuthPolicy`].
    pub fn bind_with_policy(path: &Path, policy: PeerAuthPolicy) -> Result<Self, ControlError> {
        let listener = CtlUnixListener::bind_with_policy(path, policy)?;
        Ok(Self::Owned(listener))
    }

    /// Adopts the pre-bound `AF_UNIX` control socket descriptor from macOS `launchd`.
    pub fn adopt_launchd(socket_name: &str, policy: PeerAuthPolicy) -> Result<Self, ControlError> {
        let raw_fd = activate_launchd_socket(socket_name)?;
        // SAFETY: `activate_launchd_socket` returns a valid, newly adopted listening socket fd
        // owned exclusively by this process.
        let listener = unsafe { UnixListener::from_raw_fd(raw_fd) };
        Ok(Self::Launchd { listener, policy })
    }

    /// Wraps an already-bound `launchd`-managed [`UnixListener`] that must never be unlinked
    /// on drop (`KeepAlive=false` socket-activation preservation).
    #[must_use]
    pub fn from_adopted_listener(listener: UnixListener, policy: PeerAuthPolicy) -> Self {
        Self::Launchd { listener, policy }
    }

    /// Probes macOS `launchd` for a pre-bound socket descriptor, returning `Ok(None)` when the
    /// process was not launched by `launchd` (`ESRCH` / `ENOENT`).
    pub fn adopt_launchd_if_present(
        socket_name: &str,
        policy: PeerAuthPolicy,
    ) -> Result<Option<Self>, ControlError> {
        match activate_launchd_socket_raw(socket_name)? {
            Some(raw_fd) => {
                // SAFETY: `activate_launchd_socket_raw` returns a valid, newly adopted listening
                // socket fd with `FD_CLOEXEC` set.
                let listener = unsafe { UnixListener::from_raw_fd(raw_fd) };
                Ok(Some(Self::Launchd { listener, policy }))
            }
            None => Ok(None),
        }
    }

    /// Returns the raw file descriptor for `kqueue` readiness polling.
    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Owned(l) => l.as_raw_fd(),
            Self::Launchd { listener, .. } => listener.as_raw_fd(),
        }
    }

    /// Returns the filesystem path when directly bound (or `None` when adopted from `launchd`).
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Owned(l) => Some(l.path()),
            Self::Launchd { .. } => None,
        }
    }

    /// Toggles non-blocking mode on the underlying listening socket.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), ControlError> {
        match self {
            Self::Owned(l) => l.set_nonblocking(nonblocking).map_err(ControlError::Ctl),
            Self::Launchd { listener, .. } => listener
                .set_nonblocking(nonblocking)
                .map_err(ControlError::Io),
        }
    }

    /// Accepts one connection, sets `SO_NOSIGPIPE`, and authenticates the peer via
    /// `getpeereid()` + `LOCAL_PEERPID` + `LOCAL_PEERTOKEN` + `validate_audit_token_fields`.
    pub fn accept_verified(&self) -> Result<(UnixStream, VerifiedPeer), ControlError> {
        match self {
            Self::Owned(l) => l.accept_verified().map_err(ControlError::Ctl),
            Self::Launchd { listener, policy } => {
                let (stream, _) = listener.accept()?;
                set_nosigpipe(stream.as_raw_fd())?;
                let peer = verify_peer_with_policy(stream.as_raw_fd(), policy)?;
                Ok((stream, peer))
            }
        }
    }
}

/// Validates a raw frame payload against the `256 KiB` cap and `<= 64` JSON nesting depth cap.
pub fn validate_frame_and_depth(payload: &[u8]) -> Result<(), CtlError> {
    let declared = u32::try_from(payload.len()).map_err(|_| CtlError::FrameTooLarge {
        len: payload.len(),
        max: MAX_CONTROL_FRAME_BYTES,
    })?;
    let _ = validate_frame_len(declared, MAX_CONTROL_FRAME_BYTES)?;
    check_json_depth(payload, MAX_CONTROL_JSON_DEPTH)
}

/// Re-exported fail-closed Darwin `LOCAL_PEERTOKEN` audit-token field validator.
pub fn validate_peer_audit_token(
    audit_token: &AuditToken,
    expected_euid: u32,
    expected_egid: Option<u32>,
    expected_pid: Option<i32>,
) -> Result<(), CtlError> {
    validate_audit_token_fields(audit_token, expected_euid, expected_egid, expected_pid)
}

/// Builds the default `owo-ctl` [`ServerConfig`] advertised on `control.sock`.
#[must_use]
pub fn control_server_config() -> ServerConfig {
    ServerConfig {
        daemon_version: version().to_owned(),
        max_frame_bytes: MAX_CONTROL_FRAME_BYTES as u32,
        capabilities: vec![
            "abilities.get".to_owned(),
            "command.invoke".to_owned(),
            "health.get".to_owned(),
            "update.lifecycle".to_owned(),
            CAPABILITY_LIFECYCLE.to_owned(),
        ],
        ..ServerConfig::default()
    }
}

/// Poll slice used to keep `serve_control_connection` responsive to daemon shutdown.
const PEER_POLL_SLICE: Duration = Duration::from_millis(50);

/// Waits for `fd` to become readable within `timeout`, returning `Ok(false)` if `shutdown` fires.
fn wait_readable_or_shutdown(
    fd: RawFd,
    timeout: Duration,
    shutdown: &AtomicBool,
) -> Result<bool, ControlError> {
    let deadline = Instant::now() + timeout;
    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            return Err(ControlError::Ctl(CtlError::Timeout(
                "timed out waiting for peer frame".to_owned(),
            )));
        }
        let slice = (deadline - now).min(PEER_POLL_SLICE);
        let ready = wait_ready(fd, PollInterest::Readable, slice)?;
        if ready.readable || ready.hangup {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Serves a single verified `control.sock` peer speaking `owo-ctl`.
///
/// Enforces mandatory frame #1 `hello` negotiation, `<= 256 KiB` frames, and JSON nesting
/// depth `<= 64`. Exits promptly when `shutdown` is set so idle peers never stall teardown.
/// Oversized or overly-deep frames return a structured `owo-ctl` `ResErr` before closing cleanly.
pub fn serve_control_connection<H: ControlHandler>(
    stream: UnixStream,
    peer: VerifiedPeer,
    handler: &H,
    shutdown: &AtomicBool,
    io_timeout: Duration,
) -> Result<(), ControlError> {
    let handshake_timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS).min(io_timeout);
    if !wait_readable_or_shutdown(stream.as_raw_fd(), handshake_timeout, shutdown)? {
        return Ok(());
    }

    // Auto-detect Service RPC v1 (NDJSON JSON-RPC 2.0 starting with '{') vs owo-ctl/v1
    // (u32 BE length-prefixed framing whose first byte is <= 0x00 for frames <= 256 KiB).
    let mut first_byte = [0u8; 1];
    let peeked = loop {
        // SAFETY: `stream` is a valid connected UnixStream and `first_byte` is a valid 1-byte buffer.
        let rc = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                first_byte.as_mut_ptr().cast::<libc::c_void>(),
                1,
                libc::MSG_PEEK,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(ControlError::Io(err));
        }
        break rc;
    };
    if peeked == 0 {
        return Ok(());
    }
    if first_byte[0] == b'{' {
        return serve_service_rpc_v1(stream, peer, handler, shutdown, io_timeout);
    }

    let mut session = CtlServerSession::new(stream, peer);
    let session_id = format!(
        "ses_{:08x}{:016x}",
        std::process::id(),
        SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let config = control_server_config();

    let snapshot = HelloSnapshot {
        theme_preset: ThemePreset::OwoBrass,
        config_rev: 0,
    };
    if let Err(err) = session.accept_hello(&config, session_id, snapshot) {
        // Send a structured protocol error on frame-level failures before closing.
        if matches!(
            err,
            CtlError::FrameTooLarge { .. }
                | CtlError::JsonDepthExceeded { .. }
                | CtlError::InvalidFrame(_)
                | CtlError::InvalidUtf8(_)
        ) && !is_clean_eof(&err)
        {
            let mut raw = session.into_inner();
            let err_env = Envelope::ResErr {
                id: 1,
                error: err.to_error_object(),
            };
            let _ = write_frame(&mut raw, &err_env, MAX_CONTROL_FRAME_BYTES);
        }
        return Err(ControlError::Ctl(err));
    }

    let peer = session.peer().clone();
    let max_frame_bytes = session.max_frame_bytes().min(MAX_CONTROL_FRAME_BYTES);
    let mut stream = session.into_inner();

    loop {
        if !wait_readable_or_shutdown(stream.as_raw_fd(), io_timeout, shutdown)? {
            return Ok(());
        }

        let frame = match read_frame(&mut stream, max_frame_bytes) {
            Ok(env) => env,
            Err(err) if is_clean_eof(&err) => {
                return Ok(());
            }
            Err(err) => {
                // Return structured protocol error on oversized, deep, or malformed frames.
                if matches!(
                    err,
                    CtlError::FrameTooLarge { .. }
                        | CtlError::JsonDepthExceeded { .. }
                        | CtlError::InvalidFrame(_)
                        | CtlError::InvalidUtf8(_)
                ) {
                    let err_env = Envelope::ResErr {
                        id: 1,
                        error: err.to_error_object(),
                    };
                    let _ = write_frame(&mut stream, &err_env, max_frame_bytes);
                }
                return Err(ControlError::Ctl(err));
            }
        };

        match frame {
            Envelope::Req { id, method, params } => {
                let (response, is_ok) = if method == "ping" {
                    (
                        Envelope::ResOk {
                            id,
                            result: Map::new(),
                        },
                        true,
                    )
                } else {
                    match handler.handle_request(&peer, &method, params) {
                        Ok(result) => (Envelope::ResOk { id, result }, true),
                        Err(error) => (Envelope::ResErr { id, error }, false),
                    }
                };
                write_frame(&mut stream, &response, max_frame_bytes)?;
                stream.flush()?;
                if is_ok {
                    handler.after_response_flushed(&method);
                    if shutdown.load(Ordering::Acquire) {
                        return Ok(());
                    }
                }
            }
            Envelope::Ping { ts_ms } => {
                write_frame(&mut stream, &Envelope::Pong { ts_ms }, max_frame_bytes)?;
            }
            Envelope::Pong { .. } | Envelope::Notify { .. } => {
                // Notifications and pongs do not expect a response on the control plane.
            }
            Envelope::ResOk { .. } | Envelope::ResErr { .. } | _ => {
                let err_env = Envelope::ResErr {
                    id: 1,
                    error: ErrorObject::new(
                        ErrorCode::InvalidFrame,
                        "unexpected response frame from client",
                    ),
                };
                let _ = write_frame(&mut stream, &err_env, max_frame_bytes);
                return Err(ControlError::Ctl(CtlError::InvalidFrame(
                    "unexpected response frame from client".to_owned(),
                )));
            }
        }
    }
}

/// Serves bounded `Service RPC v1` NDJSON JSON-RPC 2.0 frames (`<= 256 KiB`, JSON depth `<= 64`)
/// on an already-verified `control.sock` peer until clean EOF or `shutdown`.
fn serve_service_rpc_v1<H: ControlHandler>(
    stream: UnixStream,
    peer: VerifiedPeer,
    handler: &H,
    shutdown: &AtomicBool,
    io_timeout: Duration,
) -> Result<(), ControlError> {
    let mut writer = stream.try_clone()?;
    let raw_fd = stream.as_raw_fd();
    let mut reader = BufReader::new(stream);

    loop {
        if reader.buffer().is_empty() && !wait_readable_or_shutdown(raw_fd, io_timeout, shutdown)? {
            return Ok(());
        }

        let mut line = Vec::new();
        // Allow up to MAX_CONTROL_FRAME_BYTES + 2 bytes for optional `\r\n` before enforcing cap.
        let n = reader
            .by_ref()
            .take((MAX_CONTROL_FRAME_BYTES + 3) as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.len() > MAX_CONTROL_FRAME_BYTES {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32600,
                    "message": format!("frame exceeds maximum size ({MAX_CONTROL_FRAME_BYTES} bytes)")
                }
            });
            let _ = write_ndjson_line(&mut writer, &err_resp);
            return Err(ControlError::Ctl(CtlError::FrameTooLarge {
                len: line.len(),
                max: MAX_CONTROL_FRAME_BYTES,
            }));
        }
        if line.is_empty() {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "empty NDJSON frame" }
            });
            write_ndjson_line(&mut writer, &err_resp)?;
            continue;
        }

        if let Err(err) = check_json_depth(&line, MAX_CONTROL_JSON_DEPTH) {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": err.to_string() }
            });
            let _ = write_ndjson_line(&mut writer, &err_resp);
            return Err(ControlError::Ctl(err));
        }

        let req_val: Value = match serde_json::from_slice(&line) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                write_ndjson_line(&mut writer, &err_resp)?;
                continue;
            }
        };

        let Some(req_obj) = req_val.as_object() else {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "JSON-RPC request must be an object" }
            });
            write_ndjson_line(&mut writer, &err_resp)?;
            continue;
        };

        let id = req_obj.get("id").cloned().unwrap_or(Value::Null);
        if let Some(ver) = req_obj.get("jsonrpc")
            && ver.as_str() != Some("2.0")
        {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32600, "message": "unsupported jsonrpc version (expected \"2.0\")" }
            });
            write_ndjson_line(&mut writer, &err_resp)?;
            continue;
        }
        let Some(method) = req_obj.get("method").and_then(Value::as_str) else {
            let err_resp = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32600, "message": "JSON-RPC request missing string 'method'" }
            });
            write_ndjson_line(&mut writer, &err_resp)?;
            continue;
        };

        let params = match req_obj.get("params") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => {
                let err_resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": "JSON-RPC 'params' must be an object" }
                });
                write_ndjson_line(&mut writer, &err_resp)?;
                continue;
            }
        };

        let (resp, is_ok) = match handler.handle_request(&peer, method, params) {
            Ok(result) => {
                let result_val = if method == "tools/call" {
                    let encoded = serde_json::to_string(&Value::Object(result))
                        .unwrap_or_else(|_| "{}".to_owned());
                    serde_json::json!({
                        "content": [{ "type": "text", "text": encoded }],
                        "isError": false
                    })
                } else {
                    Value::Object(result)
                };
                (
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result_val
                    }),
                    true,
                )
            }
            Err(err) => {
                let code = match err.code {
                    ErrorCode::MethodNotFound => -32601,
                    ErrorCode::InvalidParams => -32602,
                    ErrorCode::Unauthorized => -32001,
                    _ => -32000,
                };
                (
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": code,
                            "message": err.message
                        }
                    }),
                    false,
                )
            }
        };
        write_ndjson_line(&mut writer, &resp)?;
        if is_ok {
            handler.after_response_flushed(method);
            if shutdown.load(Ordering::Acquire) {
                return Ok(());
            }
        }
    }
}

fn write_ndjson_line(writer: &mut UnixStream, value: &Value) -> Result<(), ControlError> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| ControlError::Ctl(CtlError::InvalidFrame(err.to_string())))?;
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

fn is_clean_eof(err: &CtlError) -> bool {
    match err {
        CtlError::Io { source, .. } => matches!(
            source.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::BrokenPipe
        ),
        CtlError::InvalidFrame(msg) => msg.contains("unexpected EOF while reading frame header"),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn activate_launchd_socket(socket_name: &str) -> Result<RawFd, ControlError> {
    match activate_launchd_socket_raw(socket_name)? {
        Some(fd) => Ok(fd),
        None => Err(ControlError::LaunchdActivation {
            name: socket_name.to_owned(),
            reason: "process is not managed by launchd or socket name not found".to_owned(),
        }),
    }
}

#[cfg(target_os = "macos")]
fn activate_launchd_socket_raw(socket_name: &str) -> Result<Option<RawFd>, ControlError> {
    unsafe extern "C" {
        fn launch_activate_socket(
            name: *const libc::c_char,
            fds: *mut *mut libc::c_int,
            cnt: *mut libc::size_t,
        ) -> libc::c_int;
    }

    let c_name = CString::new(socket_name).map_err(|_| ControlError::LaunchdActivation {
        name: socket_name.to_owned(),
        reason: "socket name contains NUL byte".to_owned(),
    })?;

    let mut fds: *mut libc::c_int = std::ptr::null_mut();
    let mut cnt: libc::size_t = 0;

    // SAFETY: `c_name` is a valid NUL-terminated C string; `fds` and `cnt` are valid stack
    // out-pointers populated by `launch_activate_socket`. On success, `fds` is heap-allocated
    // by libSystem and freed below with `libc::free`.
    let rc = unsafe { launch_activate_socket(c_name.as_ptr(), &mut fds, &mut cnt) };
    if rc == libc::ESRCH || rc == libc::ENOENT {
        return Ok(None);
    }
    if rc != 0 {
        return Err(ControlError::LaunchdActivation {
            name: socket_name.to_owned(),
            reason: io::Error::from_raw_os_error(rc).to_string(),
        });
    }

    if fds.is_null() || cnt == 0 {
        if !fds.is_null() {
            // SAFETY: `fds` was returned non-null by `launch_activate_socket`.
            unsafe { libc::free(fds.cast::<libc::c_void>()) };
        }
        return Err(ControlError::LaunchdActivation {
            name: socket_name.to_owned(),
            reason: "launch_activate_socket returned zero descriptors".to_owned(),
        });
    }

    // SAFETY: `fds` is non-null and `cnt >= 1`, so `fds[0]` is a valid initialized `c_int`.
    let primary_fd = unsafe { *fds };
    // Close any extra descriptors if launchd returned more than one.
    for idx in 1..cnt {
        // SAFETY: `idx < cnt` is within the bounds of the array returned by `launch_activate_socket`.
        let extra_fd = unsafe { *fds.add(idx) };
        if extra_fd >= 0 {
            // SAFETY: `extra_fd` is an open descriptor owned by this process.
            unsafe { libc::close(extra_fd) };
        }
    }
    // SAFETY: `fds` was allocated by `launch_activate_socket` and is freed exactly once.
    unsafe { libc::free(fds.cast::<libc::c_void>()) };

    if primary_fd < 0 {
        return Err(ControlError::LaunchdActivation {
            name: socket_name.to_owned(),
            reason: "launch_activate_socket returned negative descriptor".to_owned(),
        });
    }

    // Prevent future child processes from inheriting the adopted launchd listener fd.
    // SAFETY: `primary_fd` is a valid open file descriptor owned by this process.
    if unsafe { libc::fcntl(primary_fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        let err = io::Error::last_os_error();
        // SAFETY: closing `primary_fd` on setup failure avoids leaking the descriptor.
        unsafe { libc::close(primary_fd) };
        return Err(ControlError::LaunchdActivation {
            name: socket_name.to_owned(),
            reason: format!("fcntl(FD_CLOEXEC) failed: {err}"),
        });
    }

    Ok(Some(primary_fd))
}

#[cfg(not(target_os = "macos"))]
fn activate_launchd_socket(socket_name: &str) -> Result<RawFd, ControlError> {
    Err(ControlError::LaunchdActivation {
        name: socket_name.to_owned(),
        reason: "launchd socket activation is only supported on macOS".to_owned(),
    })
}

#[cfg(not(target_os = "macos"))]
fn activate_launchd_socket_raw(_socket_name: &str) -> Result<Option<RawFd>, ControlError> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use owo_ctl::INVALID_AUDIT_TOKEN;

    #[test]
    fn frame_and_json_depth_validator_enforces_256kib_and_depth_64() {
        // Exactly 256 KiB payload of flat JSON must pass.
        let mut exact_max = Vec::with_capacity(MAX_CONTROL_FRAME_BYTES);
        exact_max.extend_from_slice(b"{\"k\":\"");
        let pad_len = MAX_CONTROL_FRAME_BYTES - exact_max.len() - 2;
        exact_max.resize(exact_max.len() + pad_len, b'a');
        exact_max.extend_from_slice(b"\"}");
        assert_eq!(exact_max.len(), MAX_CONTROL_FRAME_BYTES);
        assert!(validate_frame_and_depth(&exact_max).is_ok());

        // 256 KiB + 1 must fail with FrameTooLarge.
        let mut over_max = exact_max;
        over_max.push(b' ');
        assert_eq!(over_max.len(), MAX_CONTROL_FRAME_BYTES + 1);
        assert!(matches!(
            validate_frame_and_depth(&over_max),
            Err(CtlError::FrameTooLarge { .. })
        ));

        // Depth 64 must pass.
        let mut depth_64 = Vec::with_capacity(128);
        depth_64.resize(MAX_CONTROL_JSON_DEPTH, b'[');
        depth_64.resize(MAX_CONTROL_JSON_DEPTH * 2, b']');
        assert!(validate_frame_and_depth(&depth_64).is_ok());

        // Depth 65 must fail with JsonDepthExceeded.
        let mut depth_65 = Vec::with_capacity(130);
        depth_65.resize(MAX_CONTROL_JSON_DEPTH + 1, b'[');
        depth_65.resize((MAX_CONTROL_JSON_DEPTH + 1) * 2, b']');
        assert!(matches!(
            validate_frame_and_depth(&depth_65),
            Err(CtlError::JsonDepthExceeded { max_depth: 64 })
        ));
    }

    #[test]
    fn validate_peer_audit_token_accepts_valid_and_rejects_spoofed_fields() {
        let valid: AuditToken = [501, 501, 20, 501, 20, 4242, 100, 9];
        assert!(validate_peer_audit_token(&valid, 501, Some(20), Some(4242)).is_ok());

        // All-zero and INVALID_AUDIT_TOKEN must fail closed.
        assert!(validate_peer_audit_token(&[0; 8], 501, Some(20), Some(4242)).is_err());
        assert!(
            validate_peer_audit_token(&INVALID_AUDIT_TOKEN, 501, Some(20), Some(4242)).is_err()
        );

        // Mismatched EUID, EGID, or PID must fail closed.
        assert!(matches!(
            validate_peer_audit_token(&valid, 502, Some(20), Some(4242)),
            Err(CtlError::PeerUidMismatch {
                peer_uid: 501,
                expected_uid: 502
            })
        ));
        assert!(validate_peer_audit_token(&valid, 501, Some(21), Some(4242)).is_err());
        assert!(validate_peer_audit_token(&valid, 501, Some(20), Some(9999)).is_err());

        // Zero PID in token must fail closed.
        let zero_pid: AuditToken = [501, 501, 20, 501, 20, 0, 100, 9];
        assert!(validate_peer_audit_token(&zero_pid, 501, Some(20), None).is_err());
    }
}
