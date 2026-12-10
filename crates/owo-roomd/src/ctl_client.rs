//! Outbound `owod.sock` control-plane client backed by `ReconnectMachine` and `DirWatcher`
//! (`EVFILT_VNODE` via kqueue), automatic `AbilityManifest` registration, and call-safe
//! `update.prepare` / `update.drain` handling.

use std::fmt;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use owo_ctl::{
    BackoffConfig, ClientIdentity, CommandInvokeParams, CtlClient, CtlError, DirWatcher, Envelope,
    ErrorCode, ErrorObject, EventSubscribeParams, HANDSHAKE_TIMEOUT_MS, HelloParams,
    LifecycleCloseWindowsParams, LifecycleCloseWindowsResult, LifecycleQuitParams,
    LifecycleQuitResult, LogContext, LogLevel, MAX_FRAME_BYTES, MIN_PROTOCOL_VERSION, OwoLogger,
    PROTOCOL_NAME, PROTOCOL_VERSION, PeerAuthPolicy, PeerRole, PollInterest, ReadinessState,
    ReconnectMachine, ReconnectState, StateDeltaParams, StateGetParams, StateGetResult,
    UpdateDrainParams, UpdateDrainResult, UpdatePrepareParams, UpdatePrepareResult,
    UpdateReadinessParams, read_frame, wait_ready, write_frame,
};
use owo_room_core::approval::AdmitApprovalStore;
use owo_room_core::{SERVICE_ID, version};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::control_rpc::ControlRpcDispatcher;
use crate::ctl_manifest::{ROOM_CAPABILITIES, build_register_params};
use crate::daemon::{SessionGuard, set_current_thread_utility_qos};
use crate::logging::{apply_logging_payload, emit_room_log};
use crate::policy::{CallerContext, CallerTransport, ClaimedActor, RoomPolicy};

/// Busy reason reported when `update.prepare` or `update.drain` is refused due to an active call.
pub const BUSY_REASON_ACTIVE_CALL: &str = "active_room_call";

/// Suggested retry interval in milliseconds when an update is deferred by an active call.
pub const ACTIVE_CALL_RETRY_AFTER_MS: u64 = 15_000;

/// Maximum poll slice while waiting on `owod.sock` or `DirWatcher` so shutdown stays responsive.
const POLL_SLICE: Duration = Duration::from_millis(50);

/// Observable lifecycle phase of the outbound `owod.sock` client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ClientPhase {
    /// Waiting for `owod.sock` to appear or accept connections (standalone fallback active).
    WaitingForHub = 0,
    /// Connected, handshaken, and `AbilityManifest` registered with `owod`.
    Connected = 1,
    /// Permanently halted after a fail-closed security violation (symlink, permissions, peer auth).
    SecurityHalted = 2,
    /// Graceful `update.drain` accepted and draining.
    Draining = 3,
    /// Cleanly stopped.
    Stopped = 4,
}

impl ClientPhase {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Connected,
            2 => Self::SecurityHalted,
            3 => Self::Draining,
            4 => Self::Stopped,
            _ => Self::WaitingForHub,
        }
    }
}

/// Configuration for the outbound `owod.sock` client thread.
#[derive(Clone)]
pub struct CtlClientConfig {
    /// Path to `owod.sock`.
    pub owod_socket_path: PathBuf,
    /// Optional direct `control.sock` path advertised in `register`.
    pub direct_socket_path: Option<PathBuf>,
    /// Jittered exponential backoff settings for reconnects.
    pub backoff: BackoffConfig,
    /// Deterministic PRNG seed for [`ReconnectMachine`].
    pub rng_seed: u64,
    /// Kernel peer authentication policy enforced on `owod.sock`.
    pub peer_policy: PeerAuthPolicy,
    /// When `true`, queries `control`/`logging` state and subscribes to `logging.changed`
    /// events after `register` for live `[logging]` hot reload (`policies/logging.md`).
    pub subscribe_logging: bool,
    /// Optional explicit logger updated on `logging.changed` (defaults to [`OwoLogger::global()`]).
    pub logger: Option<Arc<OwoLogger>>,
}

impl fmt::Debug for CtlClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CtlClientConfig")
            .field("owod_socket_path", &self.owod_socket_path)
            .field("direct_socket_path", &self.direct_socket_path)
            .field("backoff", &self.backoff)
            .field("rng_seed", &self.rng_seed)
            .field("peer_policy", &self.peer_policy)
            .field("subscribe_logging", &self.subscribe_logging)
            .field("has_logger", &self.logger.is_some())
            .finish()
    }
}

impl CtlClientConfig {
    /// Creates a config targeting `owod_socket_path` with default backoff and fail-closed peer auth.
    #[must_use]
    pub fn new(owod_socket_path: PathBuf, direct_socket_path: Option<PathBuf>) -> Self {
        Self {
            owod_socket_path,
            direct_socket_path,
            backoff: BackoffConfig::default(),
            rng_seed: u64::from(std::process::id()) ^ 0x524F_4F4D_4400_0001,
            peer_policy: PeerAuthPolicy::default(),
            subscribe_logging: false,
            logger: None,
        }
    }
}

/// Pure call-safe `update.prepare` policy evaluation.
///
/// Refuses readiness when `session_guard.has_active_call()` is `true` and `force` is `false`
/// or omitted; allows when `force: true` or no call is active.
pub fn evaluate_update_prepare(
    params: &UpdatePrepareParams,
    session_guard: &SessionGuard,
) -> Result<UpdatePrepareResult, ErrorObject> {
    params.validate().map_err(|err| err.to_error_object())?;

    let force = params.force.unwrap_or(false);
    let result = if session_guard.has_active_call() && !force {
        UpdatePrepareResult {
            ready: false,
            busy_reason: Some(BUSY_REASON_ACTIVE_CALL.to_owned()),
            retry_after_ms: Some(ACTIVE_CALL_RETRY_AFTER_MS),
        }
    } else {
        UpdatePrepareResult {
            ready: true,
            busy_reason: None,
            retry_after_ms: None,
        }
    };
    result.validate().map_err(|err| err.to_error_object())?;
    Ok(result)
}

/// Pure call-safe `update.drain` policy evaluation.
///
/// Returns `(result, should_drain)`:
/// - Active call + `force: false`/`None` -> `(ready: false, exiting: false, busy_reason: active_room_call), false`
/// - Active call + `force: true` or idle -> `(ready: true, flushed: true, exiting: true), true`
pub fn evaluate_update_drain(
    params: &UpdateDrainParams,
    session_guard: &SessionGuard,
) -> Result<(UpdateDrainResult, bool), ErrorObject> {
    params.validate().map_err(|err| err.to_error_object())?;

    let force = params.force.unwrap_or(false);
    if session_guard.has_active_call() && !force {
        let busy = UpdateDrainResult {
            ready: false,
            flushed: Some(false),
            exiting: Some(false),
            busy_reason: Some(BUSY_REASON_ACTIVE_CALL.to_owned()),
        };
        busy.validate().map_err(|err| err.to_error_object())?;
        return Ok((busy, false));
    }

    let ok = UpdateDrainResult {
        ready: true,
        flushed: Some(true),
        exiting: Some(true),
        busy_reason: None,
    };
    ok.validate().map_err(|err| err.to_error_object())?;
    Ok((ok, true))
}

/// Pure `lifecycle.close_windows` evaluation for headless `libexec/owo-roomd`.
///
/// Validates `params` fail-closed and returns `{ closed_count: 0 }` because any `owo ui`
/// surface is owned by `owod` / `owo-mux` while `owo-roomd` remains alive and healthy.
pub fn evaluate_lifecycle_close_windows(
    params: &LifecycleCloseWindowsParams,
) -> Result<LifecycleCloseWindowsResult, ErrorObject> {
    params.validate().map_err(|err| err.to_error_object())?;
    let result = LifecycleCloseWindowsResult {
        closed_count: 0,
        hidden: None,
    };
    result.validate().map_err(|err| err.to_error_object())?;
    Ok(result)
}

/// Pure `lifecycle.quit` evaluation enforcing fail-closed param validation and the
/// `{ accepted: true, exiting: true }` ACK-before-exit contract.
pub fn evaluate_lifecycle_quit(
    params: &LifecycleQuitParams,
) -> Result<LifecycleQuitResult, ErrorObject> {
    params.validate().map_err(|err| err.to_error_object())?;
    let result = LifecycleQuitResult {
        accepted: true,
        exiting: true,
    };
    result.validate().map_err(|err| err.to_error_object())?;
    Ok(result)
}

/// Handle to the background `owod.sock` client worker thread.
pub struct CtlClientHandle {
    phase: Arc<AtomicU8>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CtlClientHandle {
    /// Spawns the `owod.sock` client worker thread running on `QOS_CLASS_UTILITY`.
    pub fn spawn(
        config: CtlClientConfig,
        session_guard: SessionGuard,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let dispatcher = ControlRpcDispatcher::new(
            session_guard.clone(),
            AdmitApprovalStore::new(),
            RoomPolicy::standard_loaded(),
        );
        Self::spawn_with_dispatcher(config, session_guard, dispatcher, shutdown)
    }

    /// Spawns the `owod.sock` client worker thread sharing `dispatcher` with `room/control.sock`.
    pub fn spawn_with_dispatcher(
        config: CtlClientConfig,
        session_guard: SessionGuard,
        dispatcher: ControlRpcDispatcher,
        shutdown: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let phase = Arc::new(AtomicU8::new(ClientPhase::WaitingForHub as u8));
        let phase_worker = Arc::clone(&phase);
        let shutdown_worker = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("owo-room-ctl-client".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                run_ctl_client_loop(
                    config,
                    session_guard,
                    dispatcher,
                    phase_worker,
                    shutdown_worker,
                );
            })?;

        Ok(Self {
            phase,
            shutdown,
            handle: Some(handle),
        })
    }

    /// Returns the current [`ClientPhase`] of the background `owod.sock` client.
    #[must_use]
    pub fn phase(&self) -> ClientPhase {
        ClientPhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    /// Requests shutdown and joins the background worker thread.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CtlClientHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn set_phase(phase: &AtomicU8, next: ClientPhase) {
    phase.store(next as u8, Ordering::Release);
}

pub(crate) fn is_security_error(err: &CtlError) -> bool {
    matches!(
        err,
        CtlError::SymlinkRefused(_)
            | CtlError::InsecurePermissions { .. }
            | CtlError::PeerAuth(_)
            | CtlError::PeerUidMismatch { .. }
    )
}

fn run_ctl_client_loop(
    config: CtlClientConfig,
    session_guard: SessionGuard,
    dispatcher: ControlRpcDispatcher,
    phase: Arc<AtomicU8>,
    shutdown: Arc<AtomicBool>,
) {
    let mut reconnect = ReconnectMachine::new(config.backoff, config.rng_seed);
    let mut watcher = config
        .owod_socket_path
        .parent()
        .and_then(|dir| DirWatcher::new(dir).ok());

    while !shutdown.load(Ordering::Acquire) {
        set_phase(&phase, ClientPhase::WaitingForHub);
        reconnect.on_connect_start();

        // Drain stale directory events before attempting connect so any socket creation
        // racing with a failed connect still wakes `DirWatcher` without lost wakeups.
        if let Some(dir_watcher) = watcher.as_mut() {
            while matches!(dir_watcher.wait_change(Duration::ZERO), Ok(true)) {}
        }

        let connect_timeout = Duration::from_millis(HANDSHAKE_TIMEOUT_MS);
        let mut client = match CtlClient::connect_with_policy(
            &config.owod_socket_path,
            connect_timeout,
            &config.peer_policy,
        ) {
            Ok(c) => c,
            Err(err) => {
                if is_security_error(&err) {
                    let mut fields = Map::new();
                    fields.insert("error".to_owned(), Value::String(err.to_string()));
                    emit_room_log(
                        LogLevel::Error,
                        "room::ctl_client",
                        "owod.security_halted",
                        LogContext::default(),
                        fields,
                    );
                    eprintln!("owo-roomd: owod.sock security violation (halting client): {err}");
                    set_phase(&phase, ClientPhase::SecurityHalted);
                    return;
                }
                wait_backoff_or_dir_event(
                    &mut reconnect,
                    &mut watcher,
                    &config.owod_socket_path,
                    &shutdown,
                );
                continue;
            }
        };

        reconnect.on_transport_connected();
        let hello = HelloParams {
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
                instance_id: format!("owo-roomd-{}", std::process::id()),
            },
            capabilities: ROOM_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect(),
        };

        if let Err(err) = client.handshake(&hello) {
            if is_security_error(&err) {
                set_phase(&phase, ClientPhase::SecurityHalted);
                return;
            }
            wait_backoff_or_dir_event(
                &mut reconnect,
                &mut watcher,
                &config.owod_socket_path,
                &shutdown,
            );
            continue;
        }

        let reg_params = build_register_params(config.direct_socket_path.as_deref());
        let reg_map = match to_map(&reg_params) {
            Ok(m) => m,
            Err(_) => {
                wait_backoff_or_dir_event(
                    &mut reconnect,
                    &mut watcher,
                    &config.owod_socket_path,
                    &shutdown,
                );
                continue;
            }
        };

        if let Err(err) = client.call("register", reg_map) {
            if is_security_error(&err) {
                set_phase(&phase, ClientPhase::SecurityHalted);
                return;
            }
            wait_backoff_or_dir_event(
                &mut reconnect,
                &mut watcher,
                &config.owod_socket_path,
                &shutdown,
            );
            continue;
        }

        reconnect.on_handshake_complete();
        set_phase(&phase, ClientPhase::Connected);
        emit_room_log(
            LogLevel::Info,
            "room::ctl_client",
            "owod.connected",
            LogContext::default(),
            Map::new(),
        );

        if config.subscribe_logging
            && let Err(err) = subscribe_owod_logging(&mut client, config.logger.as_deref())
        {
            if is_security_error(&err) {
                set_phase(&phase, ClientPhase::SecurityHalted);
                return;
            }
            wait_backoff_or_dir_event(
                &mut reconnect,
                &mut watcher,
                &config.owod_socket_path,
                &shutdown,
            );
            continue;
        }

        let max_frame_bytes = client.max_frame_bytes().min(MAX_FRAME_BYTES);
        let mut stream = client.into_inner();
        let exit = serve_owod_session(
            &mut stream,
            max_frame_bytes,
            &session_guard,
            &dispatcher,
            config.logger.as_deref(),
            &phase,
            &shutdown,
        );

        match exit {
            SessionExit::Drained => break,
            SessionExit::HubDraining => {
                // Back off before reconnecting so a draining hub does not cause a tight spin.
                wait_backoff_or_dir_event(
                    &mut reconnect,
                    &mut watcher,
                    &config.owod_socket_path,
                    &shutdown,
                );
            }
            SessionExit::Disconnected => {}
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
    }

    if ClientPhase::from_u8(phase.load(Ordering::Acquire)) != ClientPhase::SecurityHalted {
        set_phase(&phase, ClientPhase::Stopped);
    }
}

fn wait_backoff_or_dir_event(
    reconnect: &mut ReconnectMachine,
    watcher: &mut Option<DirWatcher>,
    owod_socket_path: &Path,
    shutdown: &AtomicBool,
) {
    // Re-open DirWatcher if parent directory appeared after startup.
    if watcher.is_none()
        && let Some(parent) = owod_socket_path.parent()
    {
        *watcher = DirWatcher::new(parent).ok();
    }

    let delay = reconnect.on_failure();
    let deadline = Instant::now() + delay;

    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(POLL_SLICE);
        if let Some(dir_watcher) = watcher.as_mut() {
            match dir_watcher.wait_change(slice) {
                Ok(true) => {
                    reconnect.on_dir_event();
                    return;
                }
                Ok(false) => {}
                Err(_) => {
                    *watcher = None;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionExit {
    Drained,
    HubDraining,
    Disconnected,
}

/// Serves an active `owod.sock` session until EOF, error, `hub.draining`, `update.drain`, or `shutdown`.
fn serve_owod_session(
    stream: &mut std::os::unix::net::UnixStream,
    max_frame_bytes: usize,
    session_guard: &SessionGuard,
    dispatcher: &ControlRpcDispatcher,
    logger: Option<&OwoLogger>,
    phase: &Arc<AtomicU8>,
    shutdown: &Arc<AtomicBool>,
) -> SessionExit {
    while !shutdown.load(Ordering::Acquire) {
        let ready = match wait_ready(stream.as_raw_fd(), PollInterest::Readable, POLL_SLICE) {
            Ok(r) => r,
            Err(_) => return SessionExit::Disconnected,
        };
        if !ready.readable && !ready.hangup {
            continue;
        }

        let frame = match read_frame(stream, max_frame_bytes) {
            Ok(env) => env,
            Err(_) => return SessionExit::Disconnected,
        };

        match frame {
            Envelope::Req { id, method, params } => {
                let (reply, should_exit) = dispatch_owod_request(
                    &method,
                    params,
                    stream,
                    max_frame_bytes,
                    session_guard,
                    dispatcher,
                    phase,
                );
                let is_ok = reply.is_ok();
                let env = match reply {
                    Ok(result) => Envelope::ResOk { id, result },
                    Err(error) => Envelope::ResErr { id, error },
                };
                if write_frame(stream, &env, max_frame_bytes).is_err() {
                    if should_exit && is_ok {
                        set_phase(phase, ClientPhase::Draining);
                        shutdown.store(true, Ordering::Release);
                        return SessionExit::Drained;
                    }
                    return SessionExit::Disconnected;
                }
                let _ = stream.flush();
                if should_exit && is_ok {
                    if method == "lifecycle.quit" {
                        emit_room_log(
                            LogLevel::Info,
                            "room::ctl_client",
                            "lifecycle.quit",
                            LogContext::default(),
                            Map::new(),
                        );
                    }
                    set_phase(phase, ClientPhase::Draining);
                    shutdown.store(true, Ordering::Release);
                    return SessionExit::Drained;
                }
            }
            Envelope::Notify { method, params, .. } => {
                if method == "hub.draining" {
                    emit_room_log(
                        LogLevel::Info,
                        "room::ctl_client",
                        "owod.hub_draining",
                        LogContext::default(),
                        Map::new(),
                    );
                    return SessionExit::HubDraining;
                }
                handle_owod_logging_notify(&method, &params, logger);
            }
            Envelope::Ping { ts_ms } => {
                if write_frame(stream, &Envelope::Pong { ts_ms }, max_frame_bytes).is_err() {
                    return SessionExit::Disconnected;
                }
            }
            Envelope::ResOk { .. } | Envelope::ResErr { .. } | _ => {}
        }
    }
    SessionExit::Disconnected
}

#[allow(clippy::too_many_arguments)]
fn dispatch_owod_request(
    method: &str,
    raw_params: Map<String, Value>,
    stream: &mut std::os::unix::net::UnixStream,
    max_frame_bytes: usize,
    session_guard: &SessionGuard,
    dispatcher: &ControlRpcDispatcher,
    phase: &Arc<AtomicU8>,
) -> (Result<Map<String, Value>, ErrorObject>, bool) {
    let owod_caller = CallerContext {
        transport: CallerTransport::OwodControlPlane,
        claimed_actor: ClaimedActor::Unspecified,
        caller_id: "owod".to_owned(),
    };
    match method {
        "ping" => (Ok(Map::new()), false),
        "service/describe" => (
            to_map(&dispatcher.service_describe()).map_err(|e| e.to_error_object()),
            false,
        ),
        "ctl/call" => (
            dispatcher
                .handle_ctl_call(raw_params, &owod_caller)
                .map_err(|e| e.to_error_object()),
            false,
        ),
        "tools/call" => {
            let mcp_caller = CallerContext::mcp("owod:mcp", ClaimedActor::Unspecified);
            (
                dispatcher
                    .handle_ctl_call(raw_params, &mcp_caller)
                    .map_err(|e| e.to_error_object()),
                false,
            )
        }
        "update.prepare" => {
            let parsed: Result<UpdatePrepareParams, _> =
                serde_json::from_value(Value::Object(raw_params));
            let res = match parsed {
                Ok(params) => evaluate_update_prepare(&params, session_guard)
                    .and_then(|r| to_map(&r).map_err(|e| e.to_error_object())),
                Err(err) => Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("update.prepare: {err}"),
                )),
            };
            (res, false)
        }
        "update.drain" => {
            let parsed: Result<UpdateDrainParams, _> =
                serde_json::from_value(Value::Object(raw_params));
            let params = match parsed {
                Ok(p) => p,
                Err(err) => {
                    return (
                        Err(ErrorObject::new(
                            ErrorCode::InvalidParams,
                            format!("update.drain: {err}"),
                        )),
                        false,
                    );
                }
            };
            match evaluate_update_drain(&params, session_guard) {
                Ok((result, should_drain)) => {
                    if should_drain {
                        set_phase(phase, ClientPhase::Draining);
                        let readiness = UpdateReadinessParams {
                            service_id: SERVICE_ID.to_owned(),
                            readiness: ReadinessState::Draining,
                            busy_reason: Some("update_drain".to_owned()),
                        };
                        if let Ok(map) = to_map(&readiness) {
                            let notify = Envelope::Notify {
                                method: "update.readiness".to_owned(),
                                seq: None,
                                ts_ms: Some(system_unix_ms()),
                                params: map,
                            };
                            let _ = write_frame(stream, &notify, max_frame_bytes);
                        }
                    }
                    (
                        to_map(&result).map_err(|e| e.to_error_object()),
                        should_drain,
                    )
                }
                Err(err) => (Err(err), false),
            }
        }
        "lifecycle.close_windows" => {
            let parsed: Result<LifecycleCloseWindowsParams, _> =
                serde_json::from_value(Value::Object(raw_params));
            let res = match parsed {
                Ok(params) => evaluate_lifecycle_close_windows(&params)
                    .and_then(|r| to_map(&r).map_err(|e| e.to_error_object())),
                Err(err) => Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("lifecycle.close_windows: {err}"),
                )),
            };
            (res, false)
        }
        "lifecycle.quit" => {
            let parsed: Result<LifecycleQuitParams, _> =
                serde_json::from_value(Value::Object(raw_params));
            match parsed {
                Ok(params) => match evaluate_lifecycle_quit(&params) {
                    Ok(result) => (to_map(&result).map_err(|e| e.to_error_object()), true),
                    Err(err) => (Err(err), false),
                },
                Err(err) => (
                    Err(ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("lifecycle.quit: {err}"),
                    )),
                    false,
                ),
            }
        }
        "command.invoke" => {
            let parsed: Result<CommandInvokeParams, _> =
                serde_json::from_value(Value::Object(raw_params));
            let res = match parsed {
                Ok(params) => dispatcher.handle_command_invoke(&params, &owod_caller),
                Err(err) => Err(ErrorObject::new(
                    ErrorCode::InvalidParams,
                    format!("command.invoke: {err}"),
                )),
            };
            (res, false)
        }
        other => (
            Err(ErrorObject::new(
                ErrorCode::MethodNotFound,
                format!("unsupported method '{other}'"),
            )),
            false,
        ),
    }
}

fn subscribe_owod_logging(
    client: &mut CtlClient<std::os::unix::net::UnixStream>,
    logger: Option<&OwoLogger>,
) -> Result<(), CtlError> {
    let get_params = StateGetParams {
        service_id: Some("control".to_owned()),
        key: Some("logging".to_owned()),
    };
    let get_map = to_map(&get_params)?;
    match client.call("state.get", get_map) {
        Ok(res) => {
            if let Ok(parsed) = serde_json::from_value::<StateGetResult>(Value::Object(res)) {
                for entry in &parsed.entries {
                    if entry.service_id == "control" && entry.key == "logging" {
                        let _ = apply_logging_payload(logger, &entry.payload, "owod_state_get");
                    }
                }
            }
        }
        Err(CtlError::Remote(_)) => {}
        Err(err) => return Err(err),
    }

    let sub_params = EventSubscribeParams {
        topics: vec!["logging.changed".to_owned()],
    };
    let sub_map = to_map(&sub_params)?;
    match client.call("event.subscribe", sub_map) {
        Ok(_) | Err(CtlError::Remote(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

fn handle_owod_logging_notify(
    method: &str,
    params: &Map<String, Value>,
    logger: Option<&OwoLogger>,
) {
    match method {
        "event.emit" if params.get("topic").and_then(Value::as_str) == Some("logging.changed") => {
            if let Some(payload) = params.get("payload").and_then(Value::as_object) {
                let _ = apply_logging_payload(logger, payload, "owod_logging_changed");
            }
        }
        "state.delta" => {
            if let Ok(delta) =
                serde_json::from_value::<StateDeltaParams>(Value::Object(params.clone()))
                && delta.service_id == "control"
                && delta.key == "logging"
                && let Some(payload) = delta.payload.as_ref()
            {
                let _ = apply_logging_payload(logger, payload, "owod_state_delta");
            }
        }
        _ => {}
    }
}

pub(crate) fn to_map<T: Serialize>(value: &T) -> Result<Map<String, Value>, CtlError> {
    match serde_json::to_value(value)
        .map_err(|err| CtlError::InvalidFrame(format!("serialize value: {err}")))?
    {
        Value::Object(map) => Ok(map),
        _ => Err(CtlError::InvalidFrame(
            "expected serialized JSON object".to_owned(),
        )),
    }
}

fn system_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_machine_deterministic_transitions_and_dir_watcher_reset() {
        let cfg = BackoffConfig {
            initial_ms: 100,
            max_ms: 800,
            jitter_pct: 0,
        };
        let mut machine = ReconnectMachine::new(cfg, 42);
        assert_eq!(machine.state(), ReconnectState::Disconnected);
        assert_eq!(machine.attempt(), 0);

        machine.on_connect_start();
        assert_eq!(machine.state(), ReconnectState::Connecting);

        machine.on_transport_connected();
        assert_eq!(machine.state(), ReconnectState::Handshaking);

        machine.on_handshake_complete();
        assert_eq!(machine.state(), ReconnectState::Connected);
        assert_eq!(machine.attempt(), 0);

        // First disconnect enters WaitingBackoff(attempt=1, 100ms).
        let d1 = machine.on_failure();
        assert_eq!(d1, Duration::from_millis(100));
        assert_eq!(
            machine.state(),
            ReconnectState::WaitingBackoff {
                attempt: 1,
                delay: Duration::from_millis(100)
            }
        );

        // DirWatcher notification wakes machine back to Disconnected immediately.
        machine.on_dir_event();
        assert_eq!(machine.state(), ReconnectState::Disconnected);

        // Subsequent failure doubles backoff to 200ms.
        let d2 = machine.on_failure();
        assert_eq!(d2, Duration::from_millis(200));
        assert_eq!(machine.attempt(), 2);

        // Successful reconnect resets attempt counter to 0.
        machine.on_connect_start();
        machine.on_transport_connected();
        machine.on_handshake_complete();
        assert_eq!(machine.state(), ReconnectState::Connected);
        assert_eq!(machine.attempt(), 0);
    }

    #[test]
    fn update_prepare_and_drain_refuse_active_call_unless_force_true() -> Result<(), ErrorObject> {
        let guard = SessionGuard::new();

        // Idle: prepare and drain both allowed without force.
        let prep_idle = evaluate_update_prepare(
            &UpdatePrepareParams {
                target_version: "0.2.0".to_owned(),
                force: None,
            },
            &guard,
        )?;
        assert!(prep_idle.ready);
        assert!(prep_idle.busy_reason.is_none());

        let (drain_idle, should_drain_idle) = evaluate_update_drain(
            &UpdateDrainParams {
                target_version: "0.2.0".to_owned(),
                deadline_ms: Some(5_000),
                timeout_ms: None,
                force: Some(false),
            },
            &guard,
        )?;
        assert!(drain_idle.ready);
        assert_eq!(drain_idle.exiting, Some(true));
        assert!(should_drain_idle);

        // Active call + force=false/None -> refused.
        let active_permit = guard.enter_call();
        let prep_busy = evaluate_update_prepare(
            &UpdatePrepareParams {
                target_version: "0.2.0".to_owned(),
                force: Some(false),
            },
            &guard,
        )?;
        assert!(!prep_busy.ready);
        assert_eq!(
            prep_busy.busy_reason.as_deref(),
            Some(BUSY_REASON_ACTIVE_CALL)
        );
        assert_eq!(prep_busy.retry_after_ms, Some(ACTIVE_CALL_RETRY_AFTER_MS));

        let (drain_busy, should_drain_busy) = evaluate_update_drain(
            &UpdateDrainParams {
                target_version: "0.2.0".to_owned(),
                deadline_ms: Some(5_000),
                timeout_ms: None,
                force: None,
            },
            &guard,
        )?;
        assert!(!drain_busy.ready);
        assert_eq!(drain_busy.exiting, Some(false));
        assert_eq!(
            drain_busy.busy_reason.as_deref(),
            Some(BUSY_REASON_ACTIVE_CALL)
        );
        assert!(!should_drain_busy);

        // Active call + force=true -> allowed.
        let prep_force = evaluate_update_prepare(
            &UpdatePrepareParams {
                target_version: "0.2.0".to_owned(),
                force: Some(true),
            },
            &guard,
        )?;
        assert!(prep_force.ready);

        let (drain_force, should_drain_force) = evaluate_update_drain(
            &UpdateDrainParams {
                target_version: "0.2.0".to_owned(),
                deadline_ms: Some(5_000),
                timeout_ms: None,
                force: Some(true),
            },
            &guard,
        )?;
        assert!(drain_force.ready);
        assert_eq!(drain_force.exiting, Some(true));
        assert!(should_drain_force);

        drop(active_permit);
        assert!(!guard.has_active_call());
        Ok(())
    }

    #[test]
    fn lifecycle_close_windows_and_quit_evaluators_enforce_schema_bounds() -> Result<(), ErrorObject>
    {
        let close_all = evaluate_lifecycle_close_windows(&LifecycleCloseWindowsParams {
            surface: None,
            all: Some(true),
        })?;
        assert_eq!(close_all.closed_count, 0);
        assert_eq!(close_all.hidden, None);

        let close_surface = evaluate_lifecycle_close_windows(&LifecycleCloseWindowsParams {
            surface: Some("room".to_owned()),
            all: None,
        })?;
        assert_eq!(close_surface.closed_count, 0);

        for invalid_close in [
            LifecycleCloseWindowsParams {
                surface: None,
                all: None,
            },
            LifecycleCloseWindowsParams {
                surface: None,
                all: Some(false),
            },
            LifecycleCloseWindowsParams {
                surface: Some("room".to_owned()),
                all: Some(true),
            },
        ] {
            let err = evaluate_lifecycle_close_windows(&invalid_close);
            assert!(matches!(
                err,
                Err(ErrorObject {
                    code: ErrorCode::InvalidParams,
                    ..
                })
            ));
        }

        let quit_ok = evaluate_lifecycle_quit(&LifecycleQuitParams {
            reason: Some("user_quit".to_owned()),
            deadline_ms: Some(5_000),
        })?;
        assert!(quit_ok.accepted);
        assert!(quit_ok.exiting);

        for invalid_quit in [
            LifecycleQuitParams {
                reason: Some(String::new()),
                deadline_ms: None,
            },
            LifecycleQuitParams {
                reason: None,
                deadline_ms: Some(499),
            },
            LifecycleQuitParams {
                reason: None,
                deadline_ms: Some(60_001),
            },
        ] {
            let err = evaluate_lifecycle_quit(&invalid_quit);
            assert!(matches!(
                err,
                Err(ErrorObject {
                    code: ErrorCode::InvalidParams,
                    ..
                })
            ));
        }

        Ok(())
    }
}
