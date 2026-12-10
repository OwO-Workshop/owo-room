//! Daemon service coordinator wiring `control.sock`, `ctl_client` (`owod.sock`),
//! `SessionGuard`, `ConnectionGate`, `ConfigWatcher`, and clean shutdown lifecycle.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use owo_ctl::{
    CommandInvokeParams, ErrorCode, ErrorObject, LifecycleCloseWindowsParams, LifecycleQuitParams,
    LogContext, LogLevel, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, PeerAuthPolicy, PollInterest,
    ServiceHealthStatus, UpdateDrainParams, UpdatePrepareParams, VerifiedPeer, wait_ready,
};
use owo_room_core::approval::AdmitApprovalStore;
use owo_room_core::config::{ConfigError, RoomConfig};
use owo_room_core::{SERVICE_ID, ZERO_IDLE_PORTS, version};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::config_watch::ConfigWatcher;
use crate::control::{
    ControlError, ControlHandler, ControlListener, LAUNCHD_CONTROL_SOCKET_NAME,
    serve_control_connection,
};
use crate::control_rpc::{ControlRpcDispatcher, SpeakBridgeConfig};
use crate::ctl_client::{
    CtlClientConfig, CtlClientHandle, evaluate_lifecycle_close_windows, evaluate_lifecycle_quit,
    evaluate_update_drain, evaluate_update_prepare, to_map as ctl_to_map,
};
use crate::ctl_manifest::build_ability_manifest;
use crate::daemon::{
    CONNECTION_IO_TIMEOUT, ConnectionGate, MAX_CONNECTIONS, SessionGuard,
    set_current_thread_utility_qos,
};
use crate::logging::{LoggingConfigWatcher, emit_room_log};
use crate::mux_sync::{MuxSyncConfig, MuxSyncHandle};
use crate::policy::{CallerContext, ClaimedActor, RoomPolicy};
use crate::speak_watcher::{SpeakWatcher, SpeakWatcherConfig};

/// Accept-loop poll slice so `SIGTERM` / `SIGINT` / `update.drain` exit promptly.
const ACCEPT_POLL_SLICE: Duration = Duration::from_millis(50);

/// Errors returned while starting or running [`RoomService`].
#[derive(Debug, Error)]
pub enum ServiceError {
    /// Failed to bind or adopt `control.sock`.
    #[error(transparent)]
    Control(#[from] ControlError),

    /// Explicit `--config` file failed fail-closed loading/validation.
    #[error("config error: {0}")]
    Config(#[from] ConfigError),

    /// OS I/O error (spawning threads, configuring timeouts, etc.).
    #[error("service I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Configuration for running [`RoomService`].
#[derive(Debug, Clone)]
pub struct RoomServiceConfig {
    /// Path to bind `control.sock` when not adopting from `launchd`.
    pub socket_path: PathBuf,
    /// Path to `~/.config/owo/room.toml`.
    pub config_path: PathBuf,
    /// Optional path to `~/.config/owo/owo.toml` for standalone `kqueue` `[logging]` hot reload.
    pub owo_config_path: Option<PathBuf>,
    /// Optional `owod.sock` path for outbound control-plane registration.
    pub owod_socket_path: Option<PathBuf>,
    /// Optional Pillar 1 fallback `speak/control.sock` path (defaults to `~/Library/Application Support/owo/speak/control.sock`).
    pub speak_socket_path: Option<PathBuf>,
    /// Optional `OwO Mux` `control.sock` path for live sidebar session sync (`None` disables sync).
    pub mux_socket_path: Option<PathBuf>,
    /// Optional standalone `0600` directory for persisted Pillar 5 `apr_<hex>.json` approval cards.
    pub approvals_dir: Option<PathBuf>,
    /// Optional `mcp-policy.toml` path for fail-closed policy enforcement.
    pub policy_path: Option<PathBuf>,
    /// When `true`, strictly requires adopting `control.sock` from `launchd`.
    pub launchd: bool,
    /// When `true`, `--socket <path>` was explicitly supplied (skip auto `launchd` probe).
    pub explicit_socket: bool,
    /// When `true`, `--config <path>` was explicitly supplied (fail closed on load error).
    pub explicit_config: bool,
    /// Per-connection I/O timeout on `control.sock`.
    pub io_timeout: Duration,
    /// Maximum concurrent `control.sock` clients (default `16`).
    pub max_connections: usize,
    /// Peer authentication policy for `control.sock` and `owod.sock`.
    pub peer_policy: PeerAuthPolicy,
}

impl RoomServiceConfig {
    /// Creates a [`RoomServiceConfig`] with standard defaults (`16` max connections, `30 s` I/O timeout).
    #[must_use]
    pub fn new(socket_path: PathBuf, config_path: PathBuf) -> Self {
        Self {
            socket_path,
            config_path,
            owo_config_path: None,
            owod_socket_path: None,
            speak_socket_path: None,
            mux_socket_path: None,
            approvals_dir: None,
            policy_path: None,
            launchd: false,
            explicit_socket: false,
            explicit_config: false,
            io_timeout: CONNECTION_IO_TIMEOUT,
            max_connections: MAX_CONNECTIONS,
            peer_policy: PeerAuthPolicy::default(),
        }
    }
}

/// Shared daemon state coordinating `control.sock`, `owod.sock`, `SessionGuard`, and shutdown.
pub struct RoomService {
    session_guard: SessionGuard,
    connection_gate: ConnectionGate,
    dispatcher: ControlRpcDispatcher,
    shutdown: Arc<AtomicBool>,
    started: Instant,
    config_watcher: Option<ConfigWatcher>,
}

impl RoomService {
    /// Creates a new [`RoomService`] with the given `session_guard`, `connection_gate`,
    /// `shutdown` flag, and optional `config_watcher`.
    #[must_use]
    pub fn new(
        session_guard: SessionGuard,
        connection_gate: ConnectionGate,
        shutdown: Arc<AtomicBool>,
        config_watcher: Option<ConfigWatcher>,
    ) -> Self {
        let dispatcher = ControlRpcDispatcher::new(
            session_guard.clone(),
            AdmitApprovalStore::new(),
            RoomPolicy::standard_loaded(),
        );
        Self::with_dispatcher(
            session_guard,
            connection_gate,
            dispatcher,
            shutdown,
            config_watcher,
        )
    }

    /// Creates a new [`RoomService`] using a pre-configured [`ControlRpcDispatcher`].
    #[must_use]
    pub fn with_dispatcher(
        session_guard: SessionGuard,
        connection_gate: ConnectionGate,
        dispatcher: ControlRpcDispatcher,
        shutdown: Arc<AtomicBool>,
        config_watcher: Option<ConfigWatcher>,
    ) -> Self {
        Self {
            session_guard,
            connection_gate,
            dispatcher,
            shutdown,
            started: Instant::now(),
            config_watcher,
        }
    }

    /// Returns a reference to the shared [`ControlRpcDispatcher`].
    #[must_use]
    pub fn dispatcher(&self) -> &ControlRpcDispatcher {
        &self.dispatcher
    }

    /// Returns a handle to the daemon's [`SessionGuard`].
    #[must_use]
    pub fn session_guard(&self) -> &SessionGuard {
        &self.session_guard
    }

    /// Returns a handle to the daemon's [`ConnectionGate`].
    #[must_use]
    pub fn connection_gate(&self) -> &ConnectionGate {
        &self.connection_gate
    }

    /// Returns a clone of the shared shutdown flag.
    #[must_use]
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    /// Signals the daemon to shut down cleanly.
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    /// Returns daemon uptime in whole seconds.
    #[must_use]
    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Returns the current last-known-good [`RoomConfig`], or defaults if no watcher is active.
    #[must_use]
    pub fn current_config(&self) -> RoomConfig {
        self.config_watcher
            .as_ref()
            .map(ConfigWatcher::current_config)
            .unwrap_or_default()
    }
}

impl ControlHandler for RoomService {
    fn handle_request(
        &self,
        peer: &VerifiedPeer,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Map<String, Value>, ErrorObject> {
        let default_caller =
            CallerContext::direct(format!("pid:{}", peer.pid), ClaimedActor::Unspecified);
        match method {
            "ping" => value_to_map(json!({
                "ok": true,
                "service": SERVICE_ID,
                "version": version(),
                "pid": std::process::id(),
            })),
            "health" => value_to_map(json!({
                "status": "ok",
                "service": SERVICE_ID,
                "version": version(),
                "uptime_secs": self.uptime_secs(),
                "details": {
                    "active_call": self.session_guard.has_active_call(),
                    "zero_idle_ports": ZERO_IDLE_PORTS,
                }
            })),
            "health.get" => {
                let status = json!({
                    "daemon_status": ServiceHealthStatus::Healthy,
                    "daemon_uptime_secs": self.uptime_secs(),
                    "daemon_version": version(),
                    "daemon_protocol_version": PROTOCOL_VERSION,
                    "daemon_min_protocol_version": MIN_PROTOCOL_VERSION,
                    "services": [],
                    "active_call": self.session_guard.has_active_call(),
                    "active_connections": self.connection_gate.active_count(),
                    "zero_idle_ports": ZERO_IDLE_PORTS,
                });
                value_to_map(status)
            }
            "abilities.get" => {
                ctl_to_map(&build_ability_manifest()).map_err(|e| e.to_error_object())
            }
            "service/describe" => {
                ctl_to_map(&self.dispatcher.service_describe()).map_err(|e| e.to_error_object())
            }
            "ctl/call" => self
                .dispatcher
                .handle_ctl_call(params, &default_caller)
                .map_err(|e| e.to_error_object()),
            "tools/call" => {
                let mcp_caller =
                    CallerContext::mcp(format!("pid:{}", peer.pid), ClaimedActor::Unspecified);
                self.dispatcher
                    .handle_ctl_call(params, &mcp_caller)
                    .map_err(|e| e.to_error_object())
            }
            "update.prepare" => {
                let req: UpdatePrepareParams = serde_json::from_value(Value::Object(params))
                    .map_err(|err| {
                        ErrorObject::new(ErrorCode::InvalidParams, format!("update.prepare: {err}"))
                    })?;
                let res = evaluate_update_prepare(&req, &self.session_guard)?;
                ctl_to_map(&res).map_err(|e| e.to_error_object())
            }
            "update.drain" => {
                let req: UpdateDrainParams = serde_json::from_value(Value::Object(params))
                    .map_err(|err| {
                        ErrorObject::new(ErrorCode::InvalidParams, format!("update.drain: {err}"))
                    })?;
                let (res, should_drain) = evaluate_update_drain(&req, &self.session_guard)?;
                if should_drain {
                    self.request_shutdown();
                }
                ctl_to_map(&res).map_err(|e| e.to_error_object())
            }
            "lifecycle.close_windows" => {
                let req: LifecycleCloseWindowsParams =
                    serde_json::from_value(Value::Object(params)).map_err(|err| {
                        ErrorObject::new(
                            ErrorCode::InvalidParams,
                            format!("lifecycle.close_windows: {err}"),
                        )
                    })?;
                let res = evaluate_lifecycle_close_windows(&req)?;
                ctl_to_map(&res).map_err(|e| e.to_error_object())
            }
            "lifecycle.quit" => {
                let req: LifecycleQuitParams = serde_json::from_value(Value::Object(params))
                    .map_err(|err| {
                        ErrorObject::new(ErrorCode::InvalidParams, format!("lifecycle.quit: {err}"))
                    })?;
                let res = evaluate_lifecycle_quit(&req)?;
                ctl_to_map(&res).map_err(|e| e.to_error_object())
            }
            "command.invoke" => {
                let req: CommandInvokeParams = serde_json::from_value(Value::Object(params))
                    .map_err(|err| {
                        ErrorObject::new(ErrorCode::InvalidParams, format!("command.invoke: {err}"))
                    })?;
                self.dispatcher.handle_command_invoke(&req, &default_caller)
            }
            other => Err(ErrorObject::new(
                ErrorCode::MethodNotFound,
                format!("unsupported control method '{other}'"),
            )),
        }
    }

    fn after_response_flushed(&self, method: &str) {
        if method == "lifecycle.quit" {
            emit_room_log(
                LogLevel::Info,
                "room::service",
                "lifecycle.quit",
                LogContext::default(),
                Map::new(),
            );
            self.request_shutdown();
        }
    }
}

/// Runs the full `libexec/owo-roomd` daemon lifecycle until `shutdown` is set (by `SIGTERM`,
/// `SIGINT`, or an accepted `update.drain`).
///
/// Binds (or adopts under `--launchd`) `control.sock`, optionally starts `ConfigWatcher` and
/// the `owod.sock` `CtlClientHandle`, serves up to `max_connections` concurrent verified peers,
/// and cleans up owned sockets and `flock` on exit.
pub fn run_daemon(
    cfg: RoomServiceConfig,
    shutdown: Arc<AtomicBool>,
    session_guard: SessionGuard,
) -> Result<(), ServiceError> {
    let mut mux_cfg = MuxSyncConfig::new(cfg.mux_socket_path.clone());
    mux_cfg.peer_policy = cfg.peer_policy.clone();
    let mux_sync = MuxSyncHandle::new(mux_cfg);
    run_daemon_with_mux(cfg, shutdown, session_guard, mux_sync)
}

/// Runs the full `libexec/owo-roomd` daemon lifecycle using a caller-supplied [`MuxSyncHandle`].
pub fn run_daemon_with_mux(
    cfg: RoomServiceConfig,
    shutdown: Arc<AtomicBool>,
    session_guard: SessionGuard,
    mux_sync: MuxSyncHandle,
) -> Result<(), ServiceError> {
    // Hard invariant: idle daemon skeleton binds zero TCP/UDP/HTTPS/WSS ports.
    const { assert!(ZERO_IDLE_PORTS) };

    let listener = if cfg.launchd {
        ControlListener::adopt_launchd(LAUNCHD_CONTROL_SOCKET_NAME, cfg.peer_policy.clone())?
    } else if !cfg.explicit_socket
        && let Some(adopted) = ControlListener::adopt_launchd_if_present(
            LAUNCHD_CONTROL_SOCKET_NAME,
            cfg.peer_policy.clone(),
        )?
    {
        adopted
    } else {
        ControlListener::bind_with_policy(&cfg.socket_path, cfg.peer_policy.clone())?
    };

    run_daemon_with_listener(cfg, listener, shutdown, session_guard, mux_sync)
}

/// Runs the full `libexec/owo-roomd` daemon lifecycle using a pre-bound or `launchd`-adopted
/// [`ControlListener`].
pub fn run_daemon_with_listener(
    cfg: RoomServiceConfig,
    listener: ControlListener,
    shutdown: Arc<AtomicBool>,
    session_guard: SessionGuard,
    mux_sync: MuxSyncHandle,
) -> Result<(), ServiceError> {
    // Hard invariant: idle daemon skeleton binds zero TCP/UDP/HTTPS/WSS ports.
    const { assert!(ZERO_IDLE_PORTS) };

    listener.set_nonblocking(true)?;

    let initial_cfg = match RoomConfig::load_from_path(&cfg.config_path) {
        Ok(loaded) => loaded,
        Err(ConfigError::Io { ref source, .. })
            if !cfg.explicit_config && source.kind() == io::ErrorKind::NotFound =>
        {
            RoomConfig::default()
        }
        Err(err) if cfg.explicit_config => return Err(ServiceError::Config(err)),
        Err(err) => {
            eprintln!("owo-roomd: config load failed (using defaults): {err}");
            RoomConfig::default()
        }
    };
    let logging_watcher = cfg
        .owo_config_path
        .as_ref()
        .filter(|p| p.parent().is_some_and(std::path::Path::exists))
        .and_then(|path| match LoggingConfigWatcher::start(path.clone()) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!("owo-roomd: logging config watcher disabled: {err}");
                None
            }
        });

    let config_watcher = if cfg.config_path.parent().is_some_and(|p| p.exists()) {
        match ConfigWatcher::start(cfg.config_path.clone(), initial_cfg) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!("owo-roomd: config watcher disabled: {err}");
                None
            }
        }
    } else {
        None
    };

    let approvals = match cfg.approvals_dir.clone() {
        Some(dir) => AdmitApprovalStore::with_fallback_dir(dir),
        None => AdmitApprovalStore::new(),
    };
    let speak_watcher = if cfg.owod_socket_path.is_some() || cfg.speak_socket_path.is_some() {
        let mut watch_cfg =
            SpeakWatcherConfig::new(cfg.owod_socket_path.clone(), cfg.speak_socket_path.clone());
        watch_cfg.peer_policy = cfg.peer_policy.clone();
        match SpeakWatcher::start(watch_cfg) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!("owo-roomd: speak watcher disabled: {err}");
                None
            }
        }
    } else {
        None
    };

    let base_dispatcher = match cfg.policy_path.clone() {
        Some(policy_path) => {
            ControlRpcDispatcher::with_policy_path(session_guard.clone(), approvals, policy_path)
        }
        None => ControlRpcDispatcher::new(
            session_guard.clone(),
            approvals,
            RoomPolicy::standard_loaded(),
        ),
    };
    let speak_bridge = SpeakBridgeConfig {
        owod_socket_path: cfg.owod_socket_path.clone(),
        speak_socket_path: cfg.speak_socket_path.clone(),
        peer_policy: cfg.peer_policy.clone(),
    };
    let dispatcher = match speak_watcher.as_ref() {
        Some(watcher) => base_dispatcher.with_speak_state(watcher.handle()),
        None => base_dispatcher,
    }
    .with_speak_bridge(speak_bridge)
    .with_mux_sync(mux_sync.clone());

    let mux_speak_bridge_handle = if mux_sync.is_enabled()
        && let Some(watcher) = speak_watcher.as_ref()
    {
        let rx = watcher.subscribe();
        let disp = dispatcher.clone();
        match thread::Builder::new()
            .name("owo-room-mux-speak-sync".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                while rx.recv().is_ok() {
                    disp.sync_mux_state();
                }
            }) {
            Ok(h) => Some(h),
            Err(err) => {
                eprintln!("owo-roomd: mux speak sync bridge disabled: {err}");
                None
            }
        }
    } else {
        None
    };

    let ctl_handle = if let Some(owod_sock) = cfg.owod_socket_path.clone() {
        let mut client_cfg = CtlClientConfig::new(owod_sock, listener.path().map(PathBuf::from));
        client_cfg.peer_policy = cfg.peer_policy.clone();
        client_cfg.subscribe_logging = true;
        match CtlClientHandle::spawn_with_dispatcher(
            client_cfg,
            session_guard.clone(),
            dispatcher.clone(),
            Arc::clone(&shutdown),
        ) {
            Ok(handle) => Some(handle),
            Err(err) => {
                eprintln!("owo-roomd: failed to spawn owod.sock client: {err}");
                None
            }
        }
    } else {
        None
    };

    let service = Arc::new(RoomService::with_dispatcher(
        session_guard,
        ConnectionGate::new(cfg.max_connections),
        dispatcher,
        Arc::clone(&shutdown),
        config_watcher,
    ));

    let mut start_fields = Map::new();
    start_fields.insert("launchd".to_owned(), Value::Bool(cfg.launchd));
    start_fields.insert("zero_idle_ports".to_owned(), Value::Bool(ZERO_IDLE_PORTS));
    start_fields.insert("has_owod".to_owned(), Value::Bool(ctl_handle.is_some()));
    start_fields.insert(
        "has_logging_watcher".to_owned(),
        Value::Bool(logging_watcher.is_some()),
    );
    emit_room_log(
        LogLevel::Info,
        "room::service",
        "daemon.started",
        LogContext::default(),
        start_fields,
    );

    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    while !shutdown.load(Ordering::Acquire) {
        workers.retain(|h| !h.is_finished());

        let ready = match wait_ready(
            listener.as_raw_fd(),
            PollInterest::Readable,
            ACCEPT_POLL_SLICE,
        ) {
            Ok(r) => r,
            Err(owo_ctl::CtlError::Io { ref source, .. })
                if source.raw_os_error() == Some(libc::EBADF) =>
            {
                break;
            }
            Err(err) => {
                eprintln!("owo-roomd: listener wait_ready error: {err}");
                thread::sleep(ACCEPT_POLL_SLICE);
                continue;
            }
        };
        if !ready.readable {
            continue;
        }

        loop {
            match listener.accept_verified() {
                Ok((stream, peer)) => {
                    let Some(permit) = service.connection_gate().try_enter() else {
                        let mut fields = Map::new();
                        fields.insert(
                            "peer_pid".to_owned(),
                            Value::Number(serde_json::Number::from(peer.pid)),
                        );
                        fields.insert(
                            "max_connections".to_owned(),
                            Value::Number(serde_json::Number::from(
                                service.connection_gate().max_connections(),
                            )),
                        );
                        emit_room_log(
                            LogLevel::Warn,
                            "room::service",
                            "control.connection_refused",
                            LogContext::default(),
                            fields,
                        );
                        drop(stream);
                        continue;
                    };

                    if let Err(err) = stream.set_nonblocking(false) {
                        eprintln!("owo-roomd: set_nonblocking(false) failed: {err}");
                        drop(permit);
                        continue;
                    }
                    if let Err(err) = stream.set_read_timeout(Some(cfg.io_timeout)) {
                        eprintln!("owo-roomd: set_read_timeout failed: {err}");
                        drop(permit);
                        continue;
                    }
                    if let Err(err) = stream.set_write_timeout(Some(cfg.io_timeout)) {
                        eprintln!("owo-roomd: set_write_timeout failed: {err}");
                        drop(permit);
                        continue;
                    }

                    let svc = Arc::clone(&service);
                    let peer_shutdown = Arc::clone(&shutdown);
                    let peer_timeout = cfg.io_timeout;
                    match thread::Builder::new()
                        .name(format!("owo-room-ctl-peer-{}", peer.pid))
                        .spawn(move || {
                            let _permit = permit;
                            let _ = set_current_thread_utility_qos();
                            if let Err(err) = serve_control_connection(
                                stream,
                                peer,
                                svc.as_ref(),
                                peer_shutdown.as_ref(),
                                peer_timeout,
                            ) {
                                eprintln!("owo-roomd: control peer closed: {err}");
                            }
                        }) {
                        Ok(handle) => workers.push(handle),
                        Err(err) => {
                            eprintln!("owo-roomd: failed to spawn peer thread: {err}");
                        }
                    }
                }
                Err(ControlError::Io(ref err)) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(ControlError::Ctl(owo_ctl::CtlError::Io { ref source, .. }))
                    if source.kind() == io::ErrorKind::WouldBlock =>
                {
                    break;
                }
                Err(err) => {
                    let mut fields = Map::new();
                    fields.insert("error".to_owned(), Value::String(err.to_string()));
                    emit_room_log(
                        LogLevel::Warn,
                        "room::service",
                        "control.accept_rejected",
                        LogContext::default(),
                        fields,
                    );
                    break;
                }
            }
        }
    }

    if let Some(handle) = ctl_handle {
        handle.stop();
    }
    if let Some(watcher) = logging_watcher {
        watcher.stop();
    }
    if let Some(watcher) = speak_watcher {
        watcher.stop();
    }
    if let Some(bridge) = mux_speak_bridge_handle {
        let _ = bridge.join();
    }

    for worker in workers {
        let _ = worker.join();
    }

    let mut stop_fields = Map::new();
    stop_fields.insert(
        "uptime_secs".to_owned(),
        Value::Number(serde_json::Number::from(service.uptime_secs())),
    );
    emit_room_log(
        LogLevel::Info,
        "room::service",
        "daemon.shutdown",
        LogContext::default(),
        stop_fields,
    );

    // Tear down active room sessions, PTY grants/streams, and OwO Mux status strictly after
    // control workers have flushed any ACK-before-exit responses (lifecycle.quit / update.drain).
    service.dispatcher().shutdown_active_sessions();
    mux_sync.on_room_stopped();

    // `listener` drops here: owned `control.sock` unlinks + releases `flock`; launchd-adopted
    // sockets close our descriptor without unlinking the launchd-managed socket path.
    drop(listener);
    Ok(())
}

fn value_to_map(val: Value) -> Result<Map<String, Value>, ErrorObject> {
    match val {
        Value::Object(map) => Ok(map),
        _ => Err(ErrorObject::new(
            ErrorCode::InternalError,
            "expected JSON object",
        )),
    }
}
