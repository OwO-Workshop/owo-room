//! Tailscale Funnel (public) and Tailscale Serve (`--private`, tailnet-only) ingress control.
//!
//! Uses explicit argv arrays only (never shell interpolation) and scoped `--https=443 off`
//! teardown (never `tailscale serve reset`).

use std::time::Duration;

use serde::Deserialize;

use crate::{CommandOutput, CommandRunError, CommandRunner, IngressError};

/// Executable name for the Tailscale CLI.
pub const TAILSCALE_BIN: &str = "tailscale";

/// Scoped HTTPS port flag managed exclusively by OwO Room.
pub const TAILSCALE_HTTPS_PORT_FLAG: &str = "--https=443";

/// Tailscale exposure flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleExposure {
    /// Public internet reachability via `tailscale funnel --bg --https=443 <local_target>`.
    Funnel,
    /// Tailnet-only reachability via `tailscale serve --bg --https=443 <local_target>`.
    Private,
}

impl TailscaleExposure {
    /// Returns the exact argv array for starting this Tailscale exposure.
    #[must_use]
    pub fn start_args(self, local_target: &str) -> Vec<String> {
        let subcommand = match self {
            Self::Funnel => "funnel",
            Self::Private => "serve",
        };
        vec![
            subcommand.to_string(),
            "--bg".to_string(),
            TAILSCALE_HTTPS_PORT_FLAG.to_string(),
            local_target.to_string(),
        ]
    }

    /// Returns the exact scoped argv array for tearing down ONLY this exposure.
    ///
    /// Never returns `tailscale serve reset`.
    #[must_use]
    pub fn stop_args(self) -> Vec<String> {
        let subcommand = match self {
            Self::Funnel => "funnel",
            Self::Private => "serve",
        };
        vec![
            subcommand.to_string(),
            TAILSCALE_HTTPS_PORT_FLAG.to_string(),
            "off".to_string(),
        ]
    }
}

/// Returns the exact argv array for querying Tailscale status in JSON.
#[must_use]
pub fn status_args() -> Vec<String> {
    vec!["status".to_string(), "--json".to_string()]
}

/// Validates `local_target` before passing it to `tailscale funnel` / `tailscale serve`.
///
/// Rejects empty strings, whitespace/control characters, leading `-` (CLI flag injection),
/// and non-loopback targets.
pub fn validate_local_target(local_target: &str) -> Result<(), IngressError> {
    if local_target.is_empty() || local_target.len() > 128 {
        return Err(IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target must be 1..=128 bytes",
        });
    }
    if local_target.starts_with('-') {
        return Err(IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target must not start with '-'",
        });
    }
    if local_target.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target must contain only printable ASCII characters",
        });
    }

    // Accept either a bare local port (`8080`) or loopback `http(s)://127.0.0.1:<port>` /
    // `http(s)://[::1]:<port>` / `http(s)://localhost:<port>` / `127.0.0.1:<port>`.
    if local_target.bytes().all(|b| b.is_ascii_digit()) {
        let port: u16 = local_target
            .parse()
            .map_err(|_| IngressError::InvalidLocalTarget {
                target: local_target.to_string(),
                reason: "local target port out of range",
            })?;
        if port == 0 {
            return Err(IngressError::InvalidLocalTarget {
                target: local_target.to_string(),
                reason: "local target port must be non-zero",
            });
        }
        return Ok(());
    }

    let host_port = local_target
        .strip_prefix("http://")
        .or_else(|| local_target.strip_prefix("https://"))
        .unwrap_or(local_target);

    let port_str = host_port
        .strip_prefix("127.0.0.1:")
        .or_else(|| host_port.strip_prefix("localhost:"))
        .or_else(|| host_port.strip_prefix("[::1]:"))
        .ok_or_else(|| IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target must reference loopback (127.0.0.1, [::1], localhost) or a local port",
        })?;

    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target port must be numeric",
        });
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target port out of range",
        })?;
    if port == 0 {
        return Err(IngressError::InvalidLocalTarget {
            target: local_target.to_string(),
            reason: "local target port must be non-zero",
        });
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct TailscaleStatusJson {
    #[serde(rename = "BackendState")]
    backend_state: Option<String>,
    #[serde(rename = "Self")]
    self_node: Option<TailscaleSelfJson>,
}

#[derive(Debug, Deserialize)]
struct TailscaleSelfJson {
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
}

/// Parses `tailscale status --json` stdout and returns the normalized `https://<dns_name>` base URL.
pub fn parse_status_https_url(stdout: &str) -> Result<String, IngressError> {
    let parsed: TailscaleStatusJson =
        serde_json::from_str(stdout).map_err(|err| IngressError::InvalidTailscaleStatus {
            reason: format!("failed parsing `tailscale status --json`: {err}"),
        })?;

    if let Some(state) = parsed.backend_state.as_deref() {
        match state {
            "NeedsLogin" | "NeedsMachineAuth" => {
                return Err(IngressError::TailscaleLoggedOut {
                    remediation: "Run `tailscale login` (or sign in via the Tailscale menu bar app) and retry.",
                });
            }
            "Stopped" | "NoState" => {
                return Err(IngressError::TailscaleNotRunning {
                    remediation: "Start Tailscale (open Tailscale.app or run `tailscale up`) and retry.",
                });
            }
            "Running" => {}
            other => {
                return Err(IngressError::InvalidTailscaleStatus {
                    reason: format!("unexpected Tailscale BackendState `{other}`"),
                });
            }
        }
    }

    let raw_dns = parsed.self_node.and_then(|s| s.dns_name).ok_or_else(|| {
        IngressError::InvalidTailscaleStatus {
            reason: "`tailscale status --json` is missing `Self.DNSName`".to_string(),
        }
    })?;

    let dns = raw_dns.trim_end_matches('.');
    if dns.is_empty()
        || dns.len() > 253
        || dns
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b == b'-' || b == b'.'))
        || dns.starts_with('.')
        || dns.contains("..")
    {
        return Err(IngressError::InvalidTailscaleStatus {
            reason: format!("invalid `Self.DNSName` in Tailscale status: `{raw_dns}`"),
        });
    }

    Ok(format!("https://{dns}"))
}

/// Maps subprocess execution errors and non-zero Tailscale CLI stderr/stdout into actionable
/// typed [`IngressError`] variants.
pub fn classify_tailscale_error(
    exposure: TailscaleExposure,
    output: &CommandOutput,
) -> IngressError {
    let combined = format!("{}\n{}", output.stderr, output.stdout);
    let lower = combined.to_ascii_lowercase();

    if lower.contains("failed to connect to local tailscaled")
        || lower.contains("is tailscaled running")
        || lower.contains("tailscale is stopped")
        || lower.contains("tailscaled is not running")
        || lower.contains("backendstate: stopped")
        || lower.contains("no such file or directory") && lower.contains("tailscaled")
    {
        return IngressError::TailscaleNotRunning {
            remediation: "Start Tailscale (open Tailscale.app or run `tailscale up`) and retry.",
        };
    }

    if lower.contains("logged out")
        || lower.contains("needs login")
        || lower.contains("not logged in")
        || lower.contains("needs machine auth")
    {
        return IngressError::TailscaleLoggedOut {
            remediation: "Run `tailscale login` (or sign in via the Tailscale menu bar app) and retry.",
        };
    }

    if exposure == TailscaleExposure::Funnel
        && (lower.contains("funnel is not enabled")
            || lower.contains("funnel not available")
            || lower.contains("funnel is disabled")
            || lower.contains("enable funnel")
            || lower.contains("nodeattr") && lower.contains("funnel")
            || lower.contains("https certificates are not enabled"))
    {
        return IngressError::FunnelNotEnabled {
            remediation: "Enable HTTPS certificates and the `funnel` nodeAttr in your Tailscale admin console (https://login.tailscale.com/admin/dns and ACL policy), then retry.",
        };
    }

    let detail = output.stderr.trim();
    let message = if detail.is_empty() {
        format!("tailscale exited with code {:?}", output.status_code)
    } else {
        detail.to_string()
    };
    IngressError::CommandFailed {
        program: TAILSCALE_BIN.to_string(),
        status_code: output.status_code,
        stderr: message,
    }
}

/// Maps a [`CommandRunError`] from invoking `tailscale` into a typed [`IngressError`].
pub fn map_runner_error(err: CommandRunError) -> IngressError {
    match err {
        CommandRunError::NotFound { .. } => IngressError::TailscaleNotInstalled {
            remediation: "Install Tailscale (`brew install --cask tailscale` or https://tailscale.com/download) and ensure `tailscale` is on PATH.",
        },
        CommandRunError::TimedOut { program, timeout } => {
            IngressError::CommandTimeout { program, timeout }
        }
        CommandRunError::Io { program, reason } => IngressError::CommandFailed {
            program,
            status_code: None,
            stderr: reason,
        },
    }
}

/// Discovers the Tailscale MagicDNS HTTPS URL and activates `Funnel` or `Private` (`Serve`).
pub async fn start_tailscale_ingress(
    runner: &dyn CommandRunner,
    exposure: TailscaleExposure,
    local_target: &str,
    timeout: Duration,
) -> Result<String, IngressError> {
    validate_local_target(local_target)?;

    let status_out = runner
        .run(TAILSCALE_BIN, &status_args(), timeout)
        .await
        .map_err(map_runner_error)?;
    if !status_out.is_success() {
        return Err(classify_tailscale_error(exposure, &status_out));
    }
    let public_url = parse_status_https_url(&status_out.stdout)?;

    let start_out = runner
        .run(TAILSCALE_BIN, &exposure.start_args(local_target), timeout)
        .await
        .map_err(map_runner_error)?;
    if !start_out.is_success() {
        return Err(classify_tailscale_error(exposure, &start_out));
    }

    Ok(public_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_argv_arrays_never_invoke_serve_reset() {
        assert_eq!(
            TailscaleExposure::Funnel.start_args("http://127.0.0.1:8787"),
            vec!["funnel", "--bg", "--https=443", "http://127.0.0.1:8787"]
        );
        assert_eq!(
            TailscaleExposure::Funnel.stop_args(),
            vec!["funnel", "--https=443", "off"]
        );
        assert_eq!(
            TailscaleExposure::Private.start_args("http://127.0.0.1:8787"),
            vec!["serve", "--bg", "--https=443", "http://127.0.0.1:8787"]
        );
        assert_eq!(
            TailscaleExposure::Private.stop_args(),
            vec!["serve", "--https=443", "off"]
        );
        assert!(
            !TailscaleExposure::Funnel
                .stop_args()
                .contains(&"reset".to_string())
        );
        assert!(
            !TailscaleExposure::Private
                .stop_args()
                .contains(&"reset".to_string())
        );
    }

    #[test]
    fn status_json_parses_dns_name_and_maps_states() -> Result<(), IngressError> {
        let ok_json = r#"{"BackendState":"Running","Self":{"DNSName":"mini.tailnet-abc.ts.net."}}"#;
        assert_eq!(
            parse_status_https_url(ok_json)?,
            "https://mini.tailnet-abc.ts.net"
        );

        let stopped = r#"{"BackendState":"Stopped","Self":{"DNSName":"mini.tailnet-abc.ts.net."}}"#;
        assert!(matches!(
            parse_status_https_url(stopped),
            Err(IngressError::TailscaleNotRunning { .. })
        ));

        let logged_out = r#"{"BackendState":"NeedsLogin","Self":{"DNSName":""}}"#;
        assert!(matches!(
            parse_status_https_url(logged_out),
            Err(IngressError::TailscaleLoggedOut { .. })
        ));

        let missing_dns = r#"{"BackendState":"Running","Self":{}}"#;
        assert!(matches!(
            parse_status_https_url(missing_dns),
            Err(IngressError::InvalidTailscaleStatus { .. })
        ));
        Ok(())
    }

    #[test]
    fn stderr_classification_covers_all_actionable_errors() {
        let not_running = CommandOutput {
            status_code: Some(1),
            stdout: String::new(),
            stderr: "failed to connect to local tailscaled; is tailscaled running?".to_string(),
        };
        assert!(matches!(
            classify_tailscale_error(TailscaleExposure::Funnel, &not_running),
            IngressError::TailscaleNotRunning { .. }
        ));

        let logged_out = CommandOutput {
            status_code: Some(1),
            stdout: String::new(),
            stderr: "Tailscale is logged out. Run `tailscale login`.".to_string(),
        };
        assert!(matches!(
            classify_tailscale_error(TailscaleExposure::Private, &logged_out),
            IngressError::TailscaleLoggedOut { .. }
        ));

        let funnel_disabled = CommandOutput {
            status_code: Some(1),
            stdout: String::new(),
            stderr: "Funnel is not enabled on your tailnet.".to_string(),
        };
        assert!(matches!(
            classify_tailscale_error(TailscaleExposure::Funnel, &funnel_disabled),
            IngressError::FunnelNotEnabled { .. }
        ));
    }

    #[test]
    fn validate_local_target_rejects_flag_injection_and_non_loopback() {
        assert!(validate_local_target("http://127.0.0.1:8787").is_ok());
        assert!(validate_local_target("https://[::1]:8443").is_ok());
        assert!(validate_local_target("127.0.0.1:8787").is_ok());
        assert!(validate_local_target("8787").is_ok());

        for bad in [
            "",
            "--reset",
            "http://0.0.0.0:8787",
            "http://192.168.1.5:8787",
            "http://127.0.0.1:0",
            "http://127.0.0.1:8787; rm -rf /",
        ] {
            assert!(
                matches!(
                    validate_local_target(bad),
                    Err(IngressError::InvalidLocalTarget { .. })
                ),
                "expected InvalidLocalTarget for {bad:?}"
            );
        }
    }

    #[test]
    fn fuzz_tailscale_status_and_stderr_parsers_never_panic() {
        let mut seed: u64 = 0x1122_3344_5566_7788;
        for _ in 0..400 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (seed % 128) as usize;
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                s.push(char::from((seed >> 24) as u8));
            }
            let _ = parse_status_https_url(&s);
            let out = CommandOutput {
                status_code: Some(1),
                stdout: s.clone(),
                stderr: s,
            };
            let _ = classify_tailscale_error(TailscaleExposure::Funnel, &out);
        }
    }
}
