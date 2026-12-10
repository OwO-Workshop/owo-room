//! Fail-closed ingress controller for OwO Room (`libexec/owo-roomd`).
//!
//! Exposes the local ephemeral guest listener across four explicit user-controlled modes:
//! - [`IngressMode::Funnel`]: Public internet via `tailscale funnel --bg --https=443 <target>`
//! - [`IngressMode::Private`]: Tailnet-only via `tailscale serve --bg --https=443 <target>`
//! - [`IngressMode::Lan`]: Local RFC 1918 / IPv6 ULA (`fc00::/7`) with ephemeral SAN-bound TLS
//! - [`IngressMode::CustomUrl`]: User-provided normalized `https://` reverse-proxy origin
//!
//! All external subprocesses execute with explicit argv arrays only (zero `sh -c`), enforce
//! a strict [`DEFAULT_COMMAND_TIMEOUT`] (`10s`) with child termination on timeout, and guarantee
//! idempotent scoped teardown in both async [`IngressHandle::stop_room`] and synchronous `Drop`.

pub mod custom_url;
pub mod lan;
pub mod tailscale;

use std::fmt;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::io::AsyncReadExt;

use crate::custom_url::validate_custom_url;
use crate::lan::{LanTlsConfig, provision_lan_tls};
use crate::tailscale::{
    TAILSCALE_BIN, TailscaleExposure, classify_tailscale_error, map_runner_error,
    start_tailscale_ingress,
};

/// Strict default timeout for all external ingress subprocess invocations (10 seconds).
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Hard wall-clock bound for the synchronous `Drop` teardown fallback.
pub const DROP_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Poll interval used by [`StdSyncCommandRunner`] while waiting for bounded synchronous teardown.
const SYNC_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Explicit user-controlled ingress mode for exposing a room session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressMode {
    /// Public internet reachability via Tailscale Funnel (`tailscale funnel --bg --https=443`).
    Funnel,
    /// Tailnet-only reachability via Tailscale Serve (`--private`, `tailscale serve --bg --https=443`).
    Private,
    /// Local RFC 1918 / IPv6 ULA reachability over ephemeral self-signed HTTPS (`--lan`).
    Lan { bind_ip: IpAddr, port: u16 },
    /// Explicit user-configured `https://` reverse-proxy origin (`--url`).
    CustomUrl { public_url: String },
}

/// Typed fail-closed errors returned by [`IngressController`] and [`IngressHandle`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum IngressError {
    /// `tailscale` binary was not found on `PATH`.
    #[error("Tailscale CLI is not installed. Remediation: {remediation}")]
    TailscaleNotInstalled { remediation: &'static str },

    /// Local `tailscaled` daemon is stopped or unreachable.
    #[error("Tailscale daemon is not running. Remediation: {remediation}")]
    TailscaleNotRunning { remediation: &'static str },

    /// Local Tailscale node is logged out or requires authentication.
    #[error("Tailscale is logged out. Remediation: {remediation}")]
    TailscaleLoggedOut { remediation: &'static str },

    /// Tailscale Funnel is not enabled on the user's tailnet / node ACL.
    #[error("Tailscale Funnel is not enabled. Remediation: {remediation}")]
    FunnelNotEnabled { remediation: &'static str },

    /// External ingress subprocess exceeded the strict timeout and was terminated.
    #[error("ingress command `{program}` timed out after {}ms and was terminated", timeout.as_millis())]
    CommandTimeout { program: String, timeout: Duration },

    /// External ingress subprocess failed with a non-zero exit status or I/O error.
    #[error("ingress command `{program}` failed (exit {status_code:?}): {stderr}")]
    CommandFailed {
        program: String,
        status_code: Option<i32>,
        stderr: String,
    },

    /// `tailscale status --json` returned malformed JSON or an invalid `Self.DNSName`.
    #[error("invalid Tailscale status output: {reason}")]
    InvalidTailscaleStatus { reason: String },

    /// Local target passed to Tailscale Funnel/Serve failed fail-closed loopback validation.
    #[error("invalid local ingress target `{target}`: {reason}")]
    InvalidLocalTarget {
        target: String,
        reason: &'static str,
    },

    /// LAN bind/advertise IP was outside RFC 1918 and IPv6 ULA (`fc00::/7`) or port was zero.
    #[error("invalid LAN address `{address}`: {reason}")]
    InvalidLanAddress {
        address: String,
        reason: &'static str,
    },

    /// Ephemeral self-signed TLS certificate or `rustls` server config generation failed.
    #[error("failed provisioning ephemeral LAN TLS: {reason}")]
    TlsGeneration { reason: String },

    /// Custom `--url` failed strict `https://` validation.
    #[error("invalid custom https:// URL: {reason}")]
    InvalidCustomUrl { reason: &'static str },
}

/// Captured stdout, stderr, and exit code from an external subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    /// Returns `true` when the subprocess exited with status code `0`.
    #[must_use]
    pub const fn is_success(&self) -> bool {
        matches!(self.status_code, Some(0))
    }
}

/// Low-level subprocess execution errors returned by [`CommandRunner`] / [`SyncCommandRunner`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CommandRunError {
    /// Binary was not found (`ErrorKind::NotFound`).
    #[error("binary `{program}` not found")]
    NotFound { program: String },

    /// Subprocess exceeded `timeout` and was killed.
    #[error("command `{program}` timed out after {}ms", timeout.as_millis())]
    TimedOut { program: String, timeout: Duration },

    /// Other spawn or wait I/O failure.
    #[error("failed executing `{program}`: {reason}")]
    Io { program: String, reason: String },
}

/// Boxed future type returned by [`CommandRunner::run`].
pub type CommandFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CommandOutput, CommandRunError>> + Send + 'a>>;

/// Mockable async subprocess runner executing explicit `(program, argv)` arrays only.
///
/// Implementations MUST NEVER invoke a shell (`sh -c`).
pub trait CommandRunner: Send + Sync {
    /// Executes `program` with explicit `args` and enforces `timeout`.
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        timeout: Duration,
    ) -> CommandFuture<'a>;
}

/// Production async subprocess runner backed by `tokio::process::Command`.
///
/// Enforces `timeout` strictly, kills and reaps the child process on timeout, and never invokes
/// a shell.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioCommandRunner;

impl CommandRunner for TokioCommandRunner {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        timeout: Duration,
    ) -> CommandFuture<'a> {
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new(program);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = cmd
                .spawn()
                .map_err(|err| map_spawn_io_error(program, err))?;

            let mut stdout_pipe = child.stdout.take();
            let mut stderr_pipe = child.stderr.take();

            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(ref mut pipe) = stdout_pipe {
                    let _ = pipe.read_to_end(&mut buf).await;
                }
                buf
            });
            let stderr_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(ref mut pipe) = stderr_pipe {
                    let _ = pipe.read_to_end(&mut buf).await;
                }
                buf
            });

            let status = match tokio::time::timeout(timeout, child.wait()).await {
                Ok(Ok(status)) => status,
                Ok(Err(err)) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(CommandRunError::Io {
                        program: program.to_string(),
                        reason: err.to_string(),
                    });
                }
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(CommandRunError::TimedOut {
                        program: program.to_string(),
                        timeout,
                    });
                }
            };

            let stdout_bytes = stdout_task.await.unwrap_or_default();
            let stderr_bytes = stderr_task.await.unwrap_or_default();

            Ok(CommandOutput {
                status_code: status.code(),
                stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
            })
        })
    }
}

/// Mockable bounded synchronous subprocess runner used strictly by [`IngressHandle`]'s `Drop`
/// fallback when explicit async [`IngressHandle::stop_room`] was not called.
pub trait SyncCommandRunner: Send + Sync {
    /// Executes `program` with explicit `args` synchronously within a hard `timeout` bound.
    fn run_sync(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, CommandRunError>;
}

/// Production bounded synchronous subprocess runner backed by `std::process::Command`.
///
/// Never uses `.await` and never panics; polls `try_wait()` until `timeout` and kills/reaps
/// the child if the wall-clock bound expires.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdSyncCommandRunner;

impl SyncCommandRunner for StdSyncCommandRunner {
    fn run_sync(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, CommandRunError> {
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| map_spawn_io_error(program, err))?;

        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Ok(CommandOutput {
                        status_code: status.code(),
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(CommandRunError::TimedOut {
                            program: program.to_string(),
                            timeout,
                        });
                    }
                    thread::sleep(SYNC_POLL_INTERVAL);
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CommandRunError::Io {
                        program: program.to_string(),
                        reason: err.to_string(),
                    });
                }
            }
        }
    }
}

fn map_spawn_io_error(program: &str, err: io::Error) -> CommandRunError {
    if err.kind() == io::ErrorKind::NotFound {
        CommandRunError::NotFound {
            program: program.to_string(),
        }
    } else {
        CommandRunError::Io {
            program: program.to_string(),
            reason: err.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct TeardownSpec {
    exposure: TailscaleExposure,
    program: String,
    args: Vec<String>,
}

/// Active ingress handle holding the resolved public/reachable `https://` base URL, optional
/// ephemeral LAN TLS material, and guaranteed idempotent teardown state.
pub struct IngressHandle {
    mode: IngressMode,
    public_url: String,
    lan_tls: Option<LanTlsConfig>,
    teardown: Option<TeardownSpec>,
    torn_down: AtomicBool,
    runner: Arc<dyn CommandRunner>,
    sync_runner: Arc<dyn SyncCommandRunner>,
    command_timeout: Duration,
    drop_timeout: Duration,
}

impl fmt::Debug for IngressHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngressHandle")
            .field("mode", &self.mode)
            .field("public_url", &self.public_url)
            .field("has_lan_tls", &self.lan_tls.is_some())
            .field("torn_down", &self.torn_down.load(Ordering::Acquire))
            .finish()
    }
}

impl IngressHandle {
    /// Returns the active [`IngressMode`].
    #[must_use]
    pub fn mode(&self) -> &IngressMode {
        &self.mode
    }

    /// Returns the resolved reachable `https://` base URL for this session.
    #[must_use]
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    /// Returns the ephemeral LAN TLS configuration when running in [`IngressMode::Lan`].
    #[must_use]
    pub fn lan_tls(&self) -> Option<&LanTlsConfig> {
        self.lan_tls.as_ref()
    }

    /// Returns `true` if teardown has already run (or no external teardown is required).
    #[must_use]
    pub fn is_torn_down(&self) -> bool {
        self.teardown.is_none() || self.torn_down.load(Ordering::Acquire)
    }

    /// Explicitly tears down any active external ingress mapping (idempotent).
    ///
    /// Calling `stop_room` multiple times executes the scoped teardown command at most once
    /// and prevents the synchronous `Drop` fallback from running again.
    pub async fn stop_room(&self) -> Result<(), IngressError> {
        let Some(spec) = &self.teardown else {
            self.torn_down.store(true, Ordering::Release);
            return Ok(());
        };

        if self
            .torn_down
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }

        let out = self
            .runner
            .run(&spec.program, &spec.args, self.command_timeout)
            .await
            .map_err(map_runner_error)?;

        if !out.is_success() {
            return Err(classify_tailscale_error(spec.exposure, &out));
        }

        Ok(())
    }
}

impl Drop for IngressHandle {
    fn drop(&mut self) {
        let Some(spec) = &self.teardown else {
            return;
        };
        if self
            .torn_down
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        // Bounded synchronous fallback when async `stop_room()` was not called.
        // Never panics and never blocks beyond `self.drop_timeout`.
        let _ = self
            .sync_runner
            .run_sync(&spec.program, &spec.args, self.drop_timeout);
    }
}

/// Controller that starts and manages session ingress across all four [`IngressMode`]s.
pub struct IngressController {
    runner: Arc<dyn CommandRunner>,
    sync_runner: Arc<dyn SyncCommandRunner>,
    command_timeout: Duration,
    drop_timeout: Duration,
}

impl Default for IngressController {
    fn default() -> Self {
        Self::new()
    }
}

impl IngressController {
    /// Creates a controller with production [`TokioCommandRunner`], [`StdSyncCommandRunner`],
    /// [`DEFAULT_COMMAND_TIMEOUT`] (`10s`), and [`DROP_TEARDOWN_TIMEOUT`] (`3s`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            runner: Arc::new(TokioCommandRunner),
            sync_runner: Arc::new(StdSyncCommandRunner),
            command_timeout: DEFAULT_COMMAND_TIMEOUT,
            drop_timeout: DROP_TEARDOWN_TIMEOUT,
        }
    }

    /// Creates a controller with injected subprocess runners and timeouts (for tests & simulations).
    #[must_use]
    pub fn with_runners(
        runner: Arc<dyn CommandRunner>,
        sync_runner: Arc<dyn SyncCommandRunner>,
        command_timeout: Duration,
        drop_timeout: Duration,
    ) -> Self {
        Self {
            runner,
            sync_runner,
            command_timeout,
            drop_timeout,
        }
    }

    /// Starts the requested [`IngressMode`] targeting `local_target` (used by Tailscale modes)
    /// and returns an [`IngressHandle`] with guaranteed teardown.
    pub async fn start(
        &self,
        mode: IngressMode,
        local_target: &str,
    ) -> Result<IngressHandle, IngressError> {
        match &mode {
            IngressMode::Funnel => {
                let public_url = start_tailscale_ingress(
                    self.runner.as_ref(),
                    TailscaleExposure::Funnel,
                    local_target,
                    self.command_timeout,
                )
                .await?;
                Ok(IngressHandle {
                    mode,
                    public_url,
                    lan_tls: None,
                    teardown: Some(TeardownSpec {
                        exposure: TailscaleExposure::Funnel,
                        program: TAILSCALE_BIN.to_string(),
                        args: TailscaleExposure::Funnel.stop_args(),
                    }),
                    torn_down: AtomicBool::new(false),
                    runner: Arc::clone(&self.runner),
                    sync_runner: Arc::clone(&self.sync_runner),
                    command_timeout: self.command_timeout,
                    drop_timeout: self.drop_timeout,
                })
            }
            IngressMode::Private => {
                let public_url = start_tailscale_ingress(
                    self.runner.as_ref(),
                    TailscaleExposure::Private,
                    local_target,
                    self.command_timeout,
                )
                .await?;
                Ok(IngressHandle {
                    mode,
                    public_url,
                    lan_tls: None,
                    teardown: Some(TeardownSpec {
                        exposure: TailscaleExposure::Private,
                        program: TAILSCALE_BIN.to_string(),
                        args: TailscaleExposure::Private.stop_args(),
                    }),
                    torn_down: AtomicBool::new(false),
                    runner: Arc::clone(&self.runner),
                    sync_runner: Arc::clone(&self.sync_runner),
                    command_timeout: self.command_timeout,
                    drop_timeout: self.drop_timeout,
                })
            }
            IngressMode::Lan { bind_ip, port } => {
                let lan_tls = provision_lan_tls(*bind_ip, *port)?;
                let public_url = lan_tls.public_url().to_string();
                Ok(IngressHandle {
                    mode,
                    public_url,
                    lan_tls: Some(lan_tls),
                    teardown: None,
                    torn_down: AtomicBool::new(true),
                    runner: Arc::clone(&self.runner),
                    sync_runner: Arc::clone(&self.sync_runner),
                    command_timeout: self.command_timeout,
                    drop_timeout: self.drop_timeout,
                })
            }
            IngressMode::CustomUrl { public_url } => {
                let normalized = validate_custom_url(public_url)?;
                Ok(IngressHandle {
                    mode,
                    public_url: normalized,
                    lan_tls: None,
                    teardown: None,
                    torn_down: AtomicBool::new(true),
                    runner: Arc::clone(&self.runner),
                    sync_runner: Arc::clone(&self.sync_runner),
                    command_timeout: self.command_timeout,
                    drop_timeout: self.drop_timeout,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    use owo_room_core::config::TurnConfig;
    use owo_room_core::turn::{
        Clock, DEFAULT_TURN_TTL_SECS, TurnCredentialProvider, TurnError, TurnSecret,
        TurnSecretProvider,
    };
    use rustls::pki_types::ServerName;
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsConnector;

    use super::*;

    type Invocation = (String, Vec<String>);

    struct MockRunner {
        calls: Mutex<Vec<Invocation>>,
        responses: Mutex<VecDeque<Result<CommandOutput, CommandRunError>>>,
        delay: Duration,
    }

    impl MockRunner {
        fn new(responses: Vec<Result<CommandOutput, CommandRunError>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::from(responses)),
                delay: Duration::ZERO,
            }
        }

        fn with_delay(
            responses: Vec<Result<CommandOutput, CommandRunError>>,
            delay: Duration,
        ) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::from(responses)),
                delay,
            }
        }

        fn recorded_calls(&self) -> Vec<Invocation> {
            self.calls.lock().map(|g| g.clone()).unwrap_or_default()
        }
    }

    impl CommandRunner for MockRunner {
        fn run<'a>(
            &'a self,
            program: &'a str,
            args: &'a [String],
            timeout: Duration,
        ) -> CommandFuture<'a> {
            Box::pin(async move {
                if let Ok(mut guard) = self.calls.lock() {
                    guard.push((program.to_string(), args.to_vec()));
                }
                if !self.delay.is_zero() {
                    if self.delay > timeout {
                        tokio::time::sleep(timeout).await;
                        return Err(CommandRunError::TimedOut {
                            program: program.to_string(),
                            timeout,
                        });
                    }
                    tokio::time::sleep(self.delay).await;
                }
                let next = self.responses.lock().ok().and_then(|mut q| q.pop_front());
                next.unwrap_or_else(|| {
                    Ok(CommandOutput {
                        status_code: Some(0),
                        stdout: String::new(),
                        stderr: String::new(),
                    })
                })
            })
        }
    }

    struct MockSyncRunner {
        calls: Mutex<Vec<Invocation>>,
    }

    impl MockSyncRunner {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }

        fn recorded_calls(&self) -> Vec<Invocation> {
            self.calls.lock().map(|g| g.clone()).unwrap_or_default()
        }
    }

    impl SyncCommandRunner for MockSyncRunner {
        fn run_sync(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> Result<CommandOutput, CommandRunError> {
            if let Ok(mut guard) = self.calls.lock() {
                guard.push((program.to_string(), args.to_vec()));
            }
            Ok(CommandOutput {
                status_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn ok_status_output() -> Result<CommandOutput, CommandRunError> {
        Ok(CommandOutput {
            status_code: Some(0),
            stdout: r#"{"BackendState":"Running","Self":{"DNSName":"studio.tailnet-xyz.ts.net."}}"#
                .to_string(),
            stderr: String::new(),
        })
    }

    fn ok_empty() -> Result<CommandOutput, CommandRunError> {
        Ok(CommandOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    #[tokio::test]
    async fn funnel_start_and_idempotent_stop_uses_scoped_off() -> Result<(), IngressError> {
        let runner = Arc::new(MockRunner::new(vec![
            ok_status_output(),
            ok_empty(),
            ok_empty(),
        ]));
        let sync_runner = Arc::new(MockSyncRunner::new());
        let ctrl = IngressController::with_runners(
            runner.clone(),
            sync_runner.clone(),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );

        let handle = ctrl
            .start(IngressMode::Funnel, "http://127.0.0.1:9001")
            .await?;
        assert_eq!(handle.public_url(), "https://studio.tailnet-xyz.ts.net");
        assert!(!handle.is_torn_down());

        // First stop_room tears down; second stop_room is a no-op.
        handle.stop_room().await?;
        handle.stop_room().await?;
        assert!(handle.is_torn_down());
        drop(handle);

        let async_calls = runner.recorded_calls();
        assert_eq!(async_calls.len(), 3);
        assert_eq!(
            async_calls[0],
            (
                "tailscale".to_string(),
                vec!["status".to_string(), "--json".to_string()]
            )
        );
        assert_eq!(
            async_calls[1],
            (
                "tailscale".to_string(),
                vec![
                    "funnel".to_string(),
                    "--bg".to_string(),
                    "--https=443".to_string(),
                    "http://127.0.0.1:9001".to_string(),
                ]
            )
        );
        assert_eq!(
            async_calls[2],
            (
                "tailscale".to_string(),
                vec![
                    "funnel".to_string(),
                    "--https=443".to_string(),
                    "off".to_string(),
                ]
            )
        );
        // Drop fallback must not fire after explicit stop_room().
        assert!(sync_runner.recorded_calls().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn private_mode_uses_tailscale_serve_and_scoped_off() -> Result<(), IngressError> {
        let runner = Arc::new(MockRunner::new(vec![
            ok_status_output(),
            ok_empty(),
            ok_empty(),
        ]));
        let sync_runner = Arc::new(MockSyncRunner::new());
        let ctrl = IngressController::with_runners(
            runner.clone(),
            sync_runner.clone(),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );

        let handle = ctrl
            .start(IngressMode::Private, "http://127.0.0.1:9002")
            .await?;
        assert_eq!(handle.public_url(), "https://studio.tailnet-xyz.ts.net");
        handle.stop_room().await?;

        let calls = runner.recorded_calls();
        assert_eq!(
            calls[1].1,
            vec!["serve", "--bg", "--https=443", "http://127.0.0.1:9002"]
        );
        assert_eq!(calls[2].1, vec!["serve", "--https=443", "off"]);
        Ok(())
    }

    #[tokio::test]
    async fn forced_drop_invokes_bounded_sync_teardown_fallback() -> Result<(), IngressError> {
        let runner = Arc::new(MockRunner::new(vec![ok_status_output(), ok_empty()]));
        let sync_runner = Arc::new(MockSyncRunner::new());
        let ctrl = IngressController::with_runners(
            runner,
            sync_runner.clone(),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );

        {
            let _handle = ctrl
                .start(IngressMode::Funnel, "http://127.0.0.1:9003")
                .await?;
            // Intentionally drop without calling `stop_room().await`.
        }

        let sync_calls = sync_runner.recorded_calls();
        assert_eq!(sync_calls.len(), 1);
        assert_eq!(
            sync_calls[0],
            (
                "tailscale".to_string(),
                vec![
                    "funnel".to_string(),
                    "--https=443".to_string(),
                    "off".to_string(),
                ]
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn panic_unwind_triggers_bounded_sync_drop_teardown() -> Result<(), IngressError> {
        let runner = Arc::new(MockRunner::new(vec![ok_status_output(), ok_empty()]));
        let sync_runner = Arc::new(MockSyncRunner::new());
        let ctrl = IngressController::with_runners(
            runner,
            sync_runner.clone(),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );

        let handle = ctrl
            .start(IngressMode::Private, "http://127.0.0.1:9004")
            .await?;
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = handle;
            std::panic::resume_unwind(Box::new("simulated unwind"));
        }));
        assert!(unwound.is_err());

        let sync_calls = sync_runner.recorded_calls();
        assert_eq!(sync_calls.len(), 1);
        assert_eq!(
            sync_calls[0],
            (
                "tailscale".to_string(),
                vec![
                    "serve".to_string(),
                    "--https=443".to_string(),
                    "off".to_string(),
                ]
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_binary_and_tailscale_error_states_are_typed() {
        let missing_runner = Arc::new(MockRunner::new(vec![Err(CommandRunError::NotFound {
            program: "tailscale".to_string(),
        })]));
        let ctrl = IngressController::with_runners(
            missing_runner,
            Arc::new(MockSyncRunner::new()),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );
        let err = ctrl
            .start(IngressMode::Funnel, "http://127.0.0.1:9001")
            .await;
        assert!(matches!(
            err,
            Err(IngressError::TailscaleNotInstalled { .. })
        ));

        let funnel_disabled_runner = Arc::new(MockRunner::new(vec![
            ok_status_output(),
            Ok(CommandOutput {
                status_code: Some(1),
                stdout: String::new(),
                stderr: "Funnel is not enabled on your tailnet".to_string(),
            }),
        ]));
        let ctrl2 = IngressController::with_runners(
            funnel_disabled_runner,
            Arc::new(MockSyncRunner::new()),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );
        let err2 = ctrl2
            .start(IngressMode::Funnel, "http://127.0.0.1:9001")
            .await;
        assert!(matches!(err2, Err(IngressError::FunnelNotEnabled { .. })));
    }

    #[tokio::test]
    async fn real_tokio_runner_kills_subprocess_exceeding_timeout() {
        let runner = TokioCommandRunner;
        let started = Instant::now();
        let res = runner
            .run(
                "/bin/sleep",
                &["30".to_string()],
                Duration::from_millis(150),
            )
            .await;
        let elapsed = started.elapsed();
        assert!(matches!(res, Err(CommandRunError::TimedOut { .. })));
        assert!(
            elapsed < Duration::from_secs(2),
            "timeout teardown took too long: {elapsed:?}"
        );
    }

    #[test]
    fn real_sync_runner_kills_subprocess_exceeding_drop_timeout() {
        let runner = StdSyncCommandRunner;
        let started = Instant::now();
        let res = runner.run_sync(
            "/bin/sleep",
            &["30".to_string()],
            Duration::from_millis(120),
        );
        let elapsed = started.elapsed();
        assert!(matches!(res, Err(CommandRunError::TimedOut { .. })));
        assert!(
            elapsed < Duration::from_secs(2),
            "sync drop timeout took too long: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn simulation_flaky_hanging_subprocess_and_double_stop_race() -> Result<(), IngressError>
    {
        // 1. Hanging subprocess times out cleanly within configured bound.
        let hanging_runner = Arc::new(MockRunner::with_delay(
            vec![ok_status_output()],
            Duration::from_secs(15),
        ));
        let ctrl = IngressController::with_runners(
            hanging_runner,
            Arc::new(MockSyncRunner::new()),
            Duration::from_millis(50),
            Duration::from_millis(50),
        );
        let res = ctrl
            .start(IngressMode::Funnel, "http://127.0.0.1:9005")
            .await;
        assert!(matches!(res, Err(IngressError::CommandTimeout { .. })));

        // 2. Concurrent double-stop race runs scoped teardown exactly once.
        let race_runner = Arc::new(MockRunner::with_delay(
            vec![ok_status_output(), ok_empty(), ok_empty()],
            Duration::from_millis(10),
        ));
        let sync_runner = Arc::new(MockSyncRunner::new());
        let ctrl2 = IngressController::with_runners(
            race_runner.clone(),
            sync_runner.clone(),
            DEFAULT_COMMAND_TIMEOUT,
            DROP_TEARDOWN_TIMEOUT,
        );
        let handle = Arc::new(
            ctrl2
                .start(IngressMode::Private, "http://127.0.0.1:9006")
                .await?,
        );
        let h1 = Arc::clone(&handle);
        let h2 = Arc::clone(&handle);
        let (r1, r2) = tokio::join!(h1.stop_room(), h2.stop_room());
        r1?;
        r2?;

        let teardown_calls = race_runner
            .recorded_calls()
            .into_iter()
            .filter(|(_, args)| args.last().map(String::as_str) == Some("off"))
            .count();
        assert_eq!(teardown_calls, 1);
        assert!(sync_runner.recorded_calls().is_empty());
        Ok(())
    }

    struct FixedClock(u64);
    impl Clock for FixedClock {
        fn now_unix_secs(&self) -> Result<u64, TurnError> {
            Ok(self.0)
        }
    }

    struct FixedSecret(Vec<u8>);
    impl TurnSecretProvider for FixedSecret {
        fn load_shared_secret(
            &self,
            _service: &str,
            _account: Option<&str>,
        ) -> Result<TurnSecret, TurnError> {
            TurnSecret::new(self.0.clone())
        }
    }

    #[tokio::test]
    async fn integration_lan_tls_handshake_and_turn_provider()
    -> Result<(), Box<dyn std::error::Error>> {
        // Provision LAN TLS for a valid RFC 1918 IP and perform a real `tokio-rustls` handshake
        // over loopback TCP verifying the client trusts the ephemeral SAN-bound self-signed cert.
        let lan_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 20));
        let ctrl = IngressController::new();
        let handle = ctrl
            .start(
                IngressMode::Lan {
                    bind_ip: lan_ip,
                    port: 8443,
                },
                "http://127.0.0.1:8443",
            )
            .await?;
        assert_eq!(handle.public_url(), "https://192.168.10.20:8443");
        let Some(lan_tls) = handle.lan_tls() else {
            return Err("expected LanTlsConfig for IngressMode::Lan".into());
        };

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let acceptor = lan_tls.acceptor();

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await?;
            let mut tls_stream = acceptor.accept(tcp).await?;
            tls_stream.write_all(b"owo-room-tls-ok").await?;
            tls_stream.shutdown().await?;
            Ok::<(), io::Error>(())
        });

        let mut root_store = rustls::RootCertStore::empty();
        root_store.add(rustls::pki_types::CertificateDer::from(
            lan_tls.cert_der().to_vec(),
        ))?;
        let client_cfg = rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let stream = TcpStream::connect(addr).await?;
        let server_name = ServerName::from(lan_ip);
        let mut tls_client = connector.connect(server_name, stream).await?;
        let mut received = Vec::new();
        tls_client.read_to_end(&mut received).await?;
        server_task.await??;
        assert_eq!(received, b"owo-room-tls-ok");

        // Verify TurnCredentialProvider emits nothing when disabled and valid credentials when enabled.
        let disabled_turn = TurnCredentialProvider::with_dependencies(
            TurnConfig::default(),
            DEFAULT_TURN_TTL_SECS,
            Arc::new(FixedSecret(b"unused".to_vec())),
            Arc::new(FixedClock(1_700_000_000)),
        )?;
        assert!(disabled_turn.ice_servers_for_peer("guest-1")?.is_empty());

        let enabled_turn = TurnCredentialProvider::with_dependencies(
            TurnConfig {
                enabled: true,
                urls: vec!["turns:turn.example.org:5349?transport=tcp".to_string()],
                username: None,
                credential_keychain_service: "dev.constdecimalserrno.owo-room.turn".to_string(),
            },
            DEFAULT_TURN_TTL_SECS,
            Arc::new(FixedSecret(b"north".to_vec())),
            Arc::new(FixedClock(1_700_000_000)),
        )?;
        let ice = enabled_turn.ice_servers_for_peer("peer-alice")?;
        assert_eq!(ice.len(), 1);
        assert_eq!(ice[0].username.as_deref(), Some("1700003600:peer-alice"));
        assert_eq!(
            ice[0].credential.as_ref().map(|c| c.expose_secret()),
            Some("gCi1w8NAhBzqp7l7jVciAkpfODY=")
        );

        handle.stop_room().await?;
        Ok(())
    }
}
