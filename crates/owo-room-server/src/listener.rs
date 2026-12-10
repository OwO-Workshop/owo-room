//! Zero-idle-port ephemeral guest HTTP/WSS listener (`axum` + `rust-embed`).
//!
//! Enforces:
//! - `ZERO_IDLE_PORTS = true`: zero sockets bound while `Idle`.
//! - Strict bind-address policy: `127.0.0.1:0` for `Funnel`/`Serve`/`Custom`, validated
//!   RFC1918/ULA IP for `Lan`, never `0.0.0.0` or `::`.
//! - `/healthz`, `/r/{id}` (constant-time `RoomId` check, `404` otherwise), `/ws`
//!   (`Origin` CSWSH validation + heartbeat + `64 KiB` limit), and `rust-embed` static assets.
//! - Security headers (`CSP`, `Referrer-Policy`, `X-Content-Type-Options`, `Cache-Control`).
//! - `< 250ms` teardown sending WebSocket Close `1001` to all connected clients.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, Path, Request, State, WebSocketUpgrade};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue, ORIGIN, RETRY_AFTER, USER_AGENT,
};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use owo_room_core::ZERO_IDLE_PORTS;
use owo_room_core::approval::AdmitApprovalStore;
use owo_room_core::config::IngressMode;
use owo_room_core::lifecycle::{ActiveRoomSession, LifecycleError, RoomLifecycle, RoomState};
use owo_room_core::peer::{HostSeatToken, PeerError};
use owo_room_core::token::RoomId;
use rust_embed::Embed;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::heartbeat::HeartbeatConfig;
use crate::rate_limit::{
    ClientIpPolicy, RateLimitConfig, RateLimiter, SocketCap, extract_client_ip, retry_after_secs,
};
use crate::signaling::{IceServer, SignalingHub, resolve_ice_servers, run_signaling_session};

/// Strict Content-Security-Policy for non-entry guest routes and assets.
pub const GUEST_CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";

/// Isolated Content-Security-Policy strictly for `/r/{id}` allowing local `ghostty-web` WASM.
/// Never relaxes `owo ui room` (local control-plane retains strict zero-WASM CSP).
pub const GUEST_ROOM_ENTRY_CSP_HEADER: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'";

/// Strict Permissions-Policy for the ephemeral guest WebRTC SPA.
pub const GUEST_PERMISSIONS_POLICY_HEADER: &str =
    "camera=(self), microphone=(self), display-capture=(self), geolocation=(), payment=(), usb=()";

/// Maximum graceful drain window during room teardown before aborting stalled tasks.
/// Keeps total teardown strictly below the `250ms` SLA.
const TEARDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(120);

/// Periodic sweep interval for expiring `120s`-TTL knocking-room Pillar 5 cards.
const KNOCK_REAPER_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Embed)]
#[folder = "../../web/call/"]
struct GuestAssets;

/// Typed fail-closed errors for bind-address validation and listener lifecycle.
#[derive(Debug, Error)]
pub enum ListenerError {
    /// Lifecycle state-machine error (invalid transition, bad `max_peers`, bad origin).
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),

    /// Peer/token initialization error (e.g., OS CSPRNG failure generating `HostSeatToken`).
    #[error(transparent)]
    Peer(#[from] PeerError),

    /// Wildcard bind address (`0.0.0.0` or `::`) is strictly forbidden.
    #[error("refusing to bind wildcard address {addr} (0.0.0.0 and :: are forbidden)")]
    WildcardBindForbidden { addr: IpAddr },

    /// `--lan` mode requires an explicit RFC1918 IPv4 or ULA IPv6 interface IP.
    #[error("lan ingress mode requires a validated RFC1918/ULA interface IP")]
    MissingLanInterfaceIp,

    /// Supplied `--lan` IP is not a valid RFC1918 IPv4 or ULA (`fc00::/7`) IPv6 address.
    #[error("address {addr} is not a valid RFC1918 IPv4 or ULA IPv6 LAN address")]
    InvalidLanAddress { addr: IpAddr },

    /// Underlying OS socket bind error.
    #[error("failed to bind ephemeral guest listener on {addr}: {source}")]
    BindFailed {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// Returns `true` iff `ip` is an RFC 1918 IPv4 private address (`10/8`, `172.16/12`,
/// `192.168/16`) or an RFC 4193 IPv6 Unique Local Address (`fc00::/7`).
#[must_use]
pub const fn is_rfc1918_or_ula(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168)
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Resolves and validates the bind [`SocketAddr`] for `mode`.
///
/// - `Funnel`, `Serve`, `Custom` -> strictly `127.0.0.1:0` (never `0.0.0.0`).
/// - `Lan` -> strictly `<validated RFC1918/ULA IP>:0` (never `0.0.0.0`, `::`, loopback, or public).
pub fn resolve_bind_addr(
    mode: IngressMode,
    lan_interface_ip: Option<IpAddr>,
) -> Result<SocketAddr, ListenerError> {
    match mode {
        IngressMode::Funnel | IngressMode::Serve | IngressMode::Custom => {
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
        }
        IngressMode::Lan => {
            let ip = lan_interface_ip.ok_or(ListenerError::MissingLanInterfaceIp)?;
            if ip.is_unspecified() {
                return Err(ListenerError::WildcardBindForbidden { addr: ip });
            }
            if !is_rfc1918_or_ula(ip) {
                return Err(ListenerError::InvalidLanAddress { addr: ip });
            }
            Ok(SocketAddr::new(ip, 0))
        }
    }
}

/// Returns the fail-closed [`ClientIpPolicy`] for a given [`IngressMode`].
#[must_use]
pub const fn client_ip_policy_for_mode(mode: IngressMode) -> ClientIpPolicy {
    match mode {
        IngressMode::Funnel | IngressMode::Serve | IngressMode::Custom => {
            ClientIpPolicy::TrustedLoopbackProxy
        }
        IngressMode::Lan => ClientIpPolicy::DirectPeerOnly,
    }
}

/// Validates a WebSocket `Origin` header against the active room's `expected_origin`
/// (CSWSH defense: requires exactly one `Origin` header matching `expected_origin`).
#[must_use]
pub fn validate_ws_origin(headers: &HeaderMap, expected_origin: &str) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    let Some(first) = origins.next() else {
        return false;
    };
    if origins.next().is_some() {
        return false;
    }
    let Ok(origin_str) = first.to_str() else {
        return false;
    };
    !origin_str.is_empty() && origin_str == expected_origin
}

/// Configuration for starting an ephemeral [`RoomServer`] session.
#[derive(Debug, Clone)]
pub struct StartRoomParams {
    /// Bounded peer cap (`2..=5`).
    pub max_peers: u8,
    /// Ingress mode (`Funnel | Serve | Lan | Custom`).
    pub ingress_mode: IngressMode,
    /// Expected `https://` origin used for `/ws` CSWSH validation and universal join links.
    pub expected_origin: String,
    /// Required when `ingress_mode == IngressMode::Lan`: validated RFC1918/ULA interface IP.
    pub lan_interface_ip: Option<IpAddr>,
    /// Rate limiter configuration (defaults to `10/60s`, burst `5`, `4096` LRU).
    pub rate_limit: RateLimitConfig,
    /// Global concurrent socket cap (defaults to `32`).
    pub max_concurrent_sockets: usize,
    /// WebSocket heartbeat and frame-size configuration (defaults to `25s`/`10s`/`64 KiB`).
    pub heartbeat: HeartbeatConfig,
    /// WebRTC ICE servers delivered to admitted peers (defaults to configurable STUN when `[turn]` is absent).
    pub ice_servers: Vec<IceServer>,
    /// Optional standalone `0600` JSON fallback directory for Pillar 5 Micro-Approval Cards.
    pub approval_fallback_dir: Option<PathBuf>,
}

impl StartRoomParams {
    /// Creates standard parameters for a loopback-bound session (`Serve`/`Funnel`/`Custom`).
    #[must_use]
    pub fn loopback(
        max_peers: u8,
        ingress_mode: IngressMode,
        expected_origin: impl Into<String>,
    ) -> Self {
        Self {
            max_peers,
            ingress_mode,
            expected_origin: expected_origin.into(),
            lan_interface_ip: None,
            rate_limit: RateLimitConfig::default(),
            max_concurrent_sockets: crate::rate_limit::MAX_CONCURRENT_SOCKETS,
            heartbeat: HeartbeatConfig::default(),
            ice_servers: resolve_ice_servers(None, &[]),
            approval_fallback_dir: None,
        }
    }
}

/// Permit holder stored in request extensions so `/ws` upgrades can transfer ownership
/// of the socket slot into the long-lived WebSocket task.
#[derive(Clone)]
struct PermitSlot(Arc<Mutex<Option<OwnedSemaphorePermit>>>);

impl PermitSlot {
    fn new(permit: OwnedSemaphorePermit) -> Self {
        Self(Arc::new(Mutex::new(Some(permit))))
    }

    fn take(&self) -> Option<OwnedSemaphorePermit> {
        self.0.lock().ok().and_then(|mut guard| guard.take())
    }
}

#[derive(Clone)]
struct AppState {
    active_room_id: RoomId,
    expected_origin: String,
    client_ip_policy: ClientIpPolicy,
    rate_limiter: RateLimiter,
    socket_cap: SocketCap,
    heartbeat: HeartbeatConfig,
    signaling: Arc<SignalingHub>,
    ws_shutdown_tx: watch::Sender<bool>,
    ws_tasks: Arc<Mutex<JoinSet<()>>>,
}

struct RunningServer {
    local_addr: SocketAddr,
    http_shutdown_tx: Option<oneshot::Sender<()>>,
    ws_shutdown_tx: watch::Sender<bool>,
    server_task: JoinHandle<()>,
    reaper_task: JoinHandle<()>,
    ws_tasks: Arc<Mutex<JoinSet<()>>>,
    socket_cap: SocketCap,
    signaling: Arc<SignalingHub>,
    host_seat_token: HostSeatToken,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.ws_shutdown_tx.send_replace(true);
        if let Some(tx) = self.http_shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.reaper_task.abort();
        self.server_task.abort();
        if let Ok(mut guard) = self.ws_tasks.lock() {
            guard.abort_all();
        }
    }
}

/// Zero-idle-port ephemeral guest HTTP/WSS server driven by [`RoomLifecycle`].
///
/// While in [`RoomState::Idle`], holds zero bound sockets (`ZERO_IDLE_PORTS = true`).
pub struct RoomServer {
    lifecycle: RoomLifecycle,
    running: Option<RunningServer>,
}

impl RoomServer {
    /// Creates a new `RoomServer` in [`RoomState::Idle`] with zero bound ports.
    #[must_use]
    pub const fn new() -> Self {
        const { assert!(ZERO_IDLE_PORTS) };
        Self {
            lifecycle: RoomLifecycle::new(),
            running: None,
        }
    }

    /// Returns the current [`RoomState`].
    #[must_use]
    pub const fn state(&self) -> RoomState {
        self.lifecycle.state()
    }

    /// Returns the active [`ActiveRoomSession`], if any.
    #[must_use]
    pub const fn session(&self) -> Option<&ActiveRoomSession> {
        self.lifecycle.session()
    }

    /// Returns the bound ephemeral [`SocketAddr`] when active, or `None` when idle.
    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.running.as_ref().map(|r| r.local_addr)
    }

    /// Returns the number of currently active sockets on the guest listener (`0` when idle).
    #[must_use]
    pub fn active_sockets(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |r| r.socket_cap.active_sockets())
    }

    /// Returns the active [`SignalingHub`] handle when a room is running, or `None` when idle.
    #[must_use]
    pub fn signaling(&self) -> Option<&Arc<SignalingHub>> {
        self.running.as_ref().map(|r| &r.signaling)
    }

    /// Returns the ephemeral [`HostSeatToken`] for direct Host Browser Tab join when active.
    #[must_use]
    pub fn host_seat_token(&self) -> Option<&HostSeatToken> {
        self.running.as_ref().map(|r| &r.host_seat_token)
    }

    /// Transitions `Idle -> Starting -> Active`, binding the ephemeral `TcpListener` only
    /// during start and rolling back to `Idle` if binding fails.
    pub async fn start(&mut self, params: StartRoomParams) -> Result<SocketAddr, ListenerError> {
        let bind_addr = resolve_bind_addr(params.ingress_mode, params.lan_interface_ip)?;
        let session = self.lifecycle.begin_start(
            params.max_peers,
            params.ingress_mode,
            params.expected_origin.clone(),
        )?;
        let active_room_id = session.room_id();
        let capability_token = session.secrets().capability_token().clone();
        let max_peers = session.max_peers();
        let expected_origin = session.expected_origin().to_owned();
        let host_seat_token = match HostSeatToken::generate() {
            Ok(tok) => tok,
            Err(err) => {
                let _ = self.lifecycle.abort_start();
                return Err(ListenerError::Peer(err));
            }
        };

        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(source) => {
                let _ = self.lifecycle.abort_start();
                return Err(ListenerError::BindFailed {
                    addr: bind_addr,
                    source,
                });
            }
        };

        let local_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(source) => {
                drop(listener);
                let _ = self.lifecycle.abort_start();
                return Err(ListenerError::BindFailed {
                    addr: bind_addr,
                    source,
                });
            }
        };

        let (http_shutdown_tx, http_shutdown_rx) = oneshot::channel::<()>();
        let (ws_shutdown_tx, _) = watch::channel(false);
        let ws_tasks = Arc::new(Mutex::new(JoinSet::new()));
        let socket_cap = SocketCap::with_max(params.max_concurrent_sockets);
        let client_ip_policy = client_ip_policy_for_mode(params.ingress_mode);

        let approvals = match params.approval_fallback_dir {
            Some(dir) => AdmitApprovalStore::with_fallback_dir(dir),
            None => AdmitApprovalStore::new(),
        };
        let signaling = Arc::new(SignalingHub::new(
            active_room_id,
            capability_token,
            host_seat_token.clone(),
            max_peers,
            params.ice_servers,
            approvals,
        ));

        let state = AppState {
            active_room_id,
            expected_origin,
            client_ip_policy,
            rate_limiter: RateLimiter::with_config(params.rate_limit),
            socket_cap: socket_cap.clone(),
            heartbeat: params.heartbeat,
            signaling: Arc::clone(&signaling),
            ws_shutdown_tx: ws_shutdown_tx.clone(),
            ws_tasks: Arc::clone(&ws_tasks),
        };

        let app = build_router(state);
        let server_task = tokio::spawn(async move {
            let service = app.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(listener, service)
                .with_graceful_shutdown(async move {
                    let _ = http_shutdown_rx.await;
                })
                .await;
        });

        let reaper_hub = Arc::clone(&signaling);
        let mut reaper_shutdown = ws_shutdown_tx.subscribe();
        let reaper_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(KNOCK_REAPER_INTERVAL);
            ticker.tick().await;
            loop {
                tokio::select! {
                    biased;
                    () = async { let _ = reaper_shutdown.wait_for(|&stopped| stopped).await; } => break,
                    _ = ticker.tick() => {
                        let _ = reaper_hub.expire_pending_knocks(std::time::Instant::now());
                    }
                }
            }
        });

        let _ = self.lifecycle.finish_start()?;
        self.running = Some(RunningServer {
            local_addr,
            http_shutdown_tx: Some(http_shutdown_tx),
            ws_shutdown_tx,
            server_task,
            reaper_task,
            ws_tasks,
            socket_cap,
            signaling,
            host_seat_token,
        });

        Ok(local_addr)
    }

    /// Transitions `Active -> Stopping -> Idle`, sending WebSocket Close `1001` to all
    /// connected clients, draining/aborting tasks within `< 250ms`, releasing the
    /// `TcpListener`, and zeroizing all room secrets.
    pub async fn stop(&mut self) -> Result<(), ListenerError> {
        self.lifecycle.begin_stop()?;

        if let Some(mut running) = self.running.take() {
            // 1. Signal HTTP accept loop shutdown and latch WS watch shutdown so late
            //    upgrades immediately observe shutdown and send Close 1001.
            running.ws_shutdown_tx.send_replace(true);
            if let Some(tx) = running.http_shutdown_tx.take() {
                let _ = tx.send(());
            }

            running.reaper_task.abort();
            let _ = (&mut running.reaper_task).await;

            // 2. Drain active WebSocket tasks and the server task within TEARDOWN_DRAIN_TIMEOUT.
            let mut drained_ws = take_ws_tasks(&running.ws_tasks);
            let drain_result = tokio::time::timeout(TEARDOWN_DRAIN_TIMEOUT, async {
                while drained_ws.join_next().await.is_some() {}
                let _ = (&mut running.server_task).await;
                let mut late_ws = take_ws_tasks(&running.ws_tasks);
                while late_ws.join_next().await.is_some() {}
            })
            .await;

            if drain_result.is_err() {
                drained_ws.abort_all();
                running.server_task.abort();
                while drained_ws.join_next().await.is_some() {}
                let _ = (&mut running.server_task).await;
                let mut late_ws = take_ws_tasks(&running.ws_tasks);
                late_ws.abort_all();
                while late_ws.join_next().await.is_some() {}
            }
        }

        self.lifecycle.finish_stop()?;
        Ok(())
    }
}

impl Default for RoomServer {
    fn default() -> Self {
        Self::new()
    }
}

fn take_ws_tasks(ws_tasks: &Arc<Mutex<JoinSet<()>>>) -> JoinSet<()> {
    match ws_tasks.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(_) => JoinSet::new(),
    }
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/r/{id}", get(room_spa_handler))
        .route("/ws", get(ws_upgrade_handler))
        .route("/assets/{*path}", get(static_asset_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            rate_limit_and_headers_middleware,
        ))
        .with_state(state)
}

async fn rate_limit_and_headers_middleware(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    let client_ip = extract_client_ip(peer_addr.ip(), req.headers(), state.client_ip_policy);

    if let Err(wait) = state.rate_limiter.check(client_ip) {
        return too_many_requests_response(wait);
    }

    let permit = match state.socket_cap.try_acquire() {
        Ok(p) => p,
        Err(wait) => return too_many_requests_response(wait),
    };

    let permit_slot = PermitSlot::new(permit);
    req.extensions_mut().insert(permit_slot.clone());

    let path = req.uri().path().to_owned();
    let mut response = next.run(req).await;
    let csp = if path.starts_with("/r/") && response.status() == StatusCode::OK {
        GUEST_ROOM_ENTRY_CSP_HEADER
    } else {
        GUEST_CSP_HEADER
    };
    apply_security_headers_with_csp(response.headers_mut(), csp, is_sensitive_route(&path));
    // Dropping `permit_slot` releases the socket slot unless `/ws` took ownership.
    drop(permit_slot);
    response
}

fn is_sensitive_route(path: &str) -> bool {
    path == "/healthz" || path == "/ws" || path.starts_with("/ws/pty/") || path.starts_with("/r/")
}

fn too_many_requests_response(wait: Duration) -> Response {
    let secs = retry_after_secs(wait);
    let body = format!(r#"{{"error":"rate_limited","retry_after_secs":{secs}}}"#);
    let mut resp = (StatusCode::TOO_MANY_REQUESTS, body).into_response();
    if let Ok(val) = HeaderValue::from_str(&secs.to_string()) {
        resp.headers_mut().insert(RETRY_AFTER, val);
    }
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    apply_security_headers(resp.headers_mut(), true);
    resp
}

fn apply_security_headers(headers: &mut HeaderMap, no_store: bool) {
    apply_security_headers_with_csp(headers, GUEST_CSP_HEADER, no_store);
}

fn apply_security_headers_with_csp(headers: &mut HeaderMap, csp: &'static str, no_store: bool) {
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(csp),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static(GUEST_PERMISSIONS_POLICY_HEADER),
    );
    if no_store {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

async fn healthz_handler() -> Response {
    let mut resp = (StatusCode::OK, r#"{"status":"ok"}"#).into_response();
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp
}

async fn room_spa_handler(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let Ok(parsed_id) = RoomId::parse(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if parsed_id != state.active_room_id {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_embedded_file("index.html")
}

async fn static_asset_handler(Path(path): Path<String>) -> Response {
    if path.is_empty()
        || path.contains("..")
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_embedded_file(&path)
}

fn serve_embedded_file(path: &str) -> Response {
    let body = if let Some(shared) = owo_room_core::shared_ui_kit_asset(path) {
        shared.to_vec()
    } else if let Some(file) = GuestAssets::get(path) {
        file.data.into_owned()
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = mime_for_path(path);
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp
}

fn mime_for_path(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".wasm") {
        "application/wasm"
    } else if path.ends_with(".woff2") {
        "font/woff2"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

async fn ws_upgrade_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    req_permit: axum::Extension<PermitSlot>,
) -> Response {
    if *state.ws_shutdown_tx.borrow() {
        return (StatusCode::SERVICE_UNAVAILABLE, "room closing").into_response();
    }
    if !validate_ws_origin(&headers, &state.expected_origin) {
        return (StatusCode::FORBIDDEN, "invalid or missing Origin").into_response();
    }

    // Transfer the socket cap permit into the upgraded WebSocket task so it stays
    // held until the WebSocket connection closes.
    let ws_permit = req_permit.0.take();
    let heartbeat_cfg = state.heartbeat;
    let shutdown_rx = state.ws_shutdown_tx.subscribe();
    let ws_tasks = Arc::clone(&state.ws_tasks);
    let signaling = Arc::clone(&state.signaling);
    let client_ip = extract_client_ip(peer_addr.ip(), &headers, state.client_ip_policy);
    let user_agent = headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    ws.max_message_size(heartbeat_cfg.max_message_bytes)
        .max_frame_size(heartbeat_cfg.max_message_bytes)
        .on_upgrade(move |socket| async move {
            let task = async move {
                let _permit = ws_permit;
                let _ = run_signaling_session(
                    socket,
                    heartbeat_cfg,
                    shutdown_rx,
                    signaling,
                    client_ip,
                    user_agent,
                )
                .await;
            };
            if let Ok(mut guard) = ws_tasks.lock() {
                // Reap any completed tasks opportunistically to keep JoinSet bounded.
                while guard.try_join_next().is_some() {}
                guard.spawn(task);
            } else {
                task.await;
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn bind_address_invariants_reject_wildcard_and_non_lan_ips() -> Result<(), ListenerError> {
        // Funnel, Serve, Custom always bind strictly 127.0.0.1:0
        for mode in [IngressMode::Funnel, IngressMode::Serve, IngressMode::Custom] {
            let addr = resolve_bind_addr(mode, None)?;
            assert_eq!(addr, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
        }

        // Valid RFC1918 and ULA LAN addresses accepted
        for valid_lan in [
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 31, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 100)),
            IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1)),
            IpAddr::V6(Ipv6Addr::new(0xfc12, 0x3456, 0, 0, 0, 0, 0, 1)),
        ] {
            let addr = resolve_bind_addr(IngressMode::Lan, Some(valid_lan))?;
            assert_eq!(addr, SocketAddr::new(valid_lan, 0));
        }

        // Wildcard 0.0.0.0 and :: strictly forbidden
        assert!(matches!(
            resolve_bind_addr(IngressMode::Lan, Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
            Err(ListenerError::WildcardBindForbidden { .. })
        ));
        assert!(matches!(
            resolve_bind_addr(IngressMode::Lan, Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED))),
            Err(ListenerError::WildcardBindForbidden { .. })
        ));

        // Missing LAN IP rejected
        assert!(matches!(
            resolve_bind_addr(IngressMode::Lan, None),
            Err(ListenerError::MissingLanInterfaceIp)
        ));

        // Loopback, public, link-local, and non-RFC1918 172.x rejected in --lan mode
        for invalid_lan in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 15, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1)),
        ] {
            assert!(
                matches!(
                    resolve_bind_addr(IngressMode::Lan, Some(invalid_lan)),
                    Err(ListenerError::InvalidLanAddress { .. })
                ),
                "expected InvalidLanAddress for {invalid_lan}"
            );
        }
        Ok(())
    }

    #[test]
    fn ws_origin_validation_rejects_missing_and_foreign_origins() {
        let expected = "https://room.tail1234.ts.net";
        let mut headers = HeaderMap::new();
        assert!(!validate_ws_origin(&headers, expected));

        if let Ok(val) = HeaderValue::from_str(expected) {
            headers.insert(ORIGIN, val);
        }
        assert!(validate_ws_origin(&headers, expected));

        // Duplicate Origin headers must be rejected
        if let Ok(val) = HeaderValue::from_str("https://evil.example") {
            headers.append(ORIGIN, val);
        }
        assert!(!validate_ws_origin(&headers, expected));

        for foreign in [
            "",
            "http://room.tail1234.ts.net",
            "https://evil.example",
            "https://room.tail1234.ts.net.evil.example",
            "https://room.tail1234.ts.net/",
            "null",
        ] {
            headers.clear();
            if let Ok(val) = HeaderValue::from_str(foreign) {
                headers.insert(ORIGIN, val);
            }
            assert!(
                !validate_ws_origin(&headers, expected),
                "expected Origin rejection for {foreign:?}"
            );
        }
    }

    #[tokio::test]
    async fn direct_peer_only_policy_ignores_xff_over_live_http()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        let listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
        let addr = listener.local_addr()?;
        let (ws_shutdown_tx, _) = watch::channel(false);
        let active_room_id = RoomId::generate()?;
        let signaling = Arc::new(SignalingHub::new(
            active_room_id,
            owo_room_core::token::CapabilityToken::generate()?,
            HostSeatToken::generate()?,
            5,
            resolve_ice_servers(None, &[]),
            AdmitApprovalStore::new(),
        ));
        let state = AppState {
            active_room_id,
            expected_origin: "https://room.local".to_owned(),
            client_ip_policy: ClientIpPolicy::DirectPeerOnly,
            rate_limiter: RateLimiter::new(),
            socket_cap: SocketCap::new(),
            heartbeat: HeartbeatConfig::default(),
            signaling,
            ws_shutdown_tx,
            ws_tasks: Arc::new(Mutex::new(JoinSet::new())),
        };
        let app = build_router(state);
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        for i in 0..6u8 {
            let mut stream = TcpStream::connect(addr).await?;
            let req = format!(
                "GET /healthz HTTP/1.1\r\nHost: {addr}\r\nX-Forwarded-For: 198.51.100.{}\r\nConnection: close\r\n\r\n",
                i + 1
            );
            stream.write_all(req.as_bytes()).await?;
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).await?;
            let resp = String::from_utf8_lossy(&buf);
            if i < 5 {
                assert!(resp.starts_with("HTTP/1.1 200"), "req {i}: {resp}");
            } else {
                assert!(resp.starts_with("HTTP/1.1 429"), "req {i}: {resp}");
                assert!(resp.to_ascii_lowercase().contains("retry-after:"));
            }
        }
        task.abort();
        Ok(())
    }
}
