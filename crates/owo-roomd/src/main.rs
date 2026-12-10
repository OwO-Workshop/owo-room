//! CLI entrypoint for `libexec/owo-roomd` supporting `--launchd`, `--socket <path>`,
//! `--config <path>`, `--version`, `--help`, and graceful `SIGTERM` / `SIGINT` shutdown.

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use owo_room_core::paths::RoomPaths;
use owo_room_core::{DAEMON_BIN_NAME, ZERO_IDLE_PORTS, version};
use owo_roomd::daemon::{SessionGuard, SignalWatcher, set_current_thread_utility_qos};
use owo_roomd::service::{RoomServiceConfig, run_daemon};

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Version,
    Help,
    Serve {
        launchd: bool,
        socket: Option<PathBuf>,
        config: Option<PathBuf>,
    },
}

fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() {
        return Ok(CliAction::Serve {
            launchd: false,
            socket: None,
            config: None,
        });
    }

    let mut launchd = false;
    let mut socket: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;
    let mut idx = 0;

    while idx < items.len() {
        match items[idx].as_str() {
            "--version" | "-V" => {
                if items.len() != 1 {
                    return Err("--version cannot be combined with other arguments".to_owned());
                }
                return Ok(CliAction::Version);
            }
            "--help" | "-h" => {
                if items.len() != 1 {
                    return Err("--help cannot be combined with other arguments".to_owned());
                }
                return Ok(CliAction::Help);
            }
            "--launchd" => {
                launchd = true;
                idx += 1;
            }
            "--socket" => {
                let Some(val) = items.get(idx + 1) else {
                    return Err("--socket requires <PATH>".to_owned());
                };
                if val.is_empty() || val.starts_with('-') {
                    return Err("--socket requires a valid <PATH>".to_owned());
                }
                socket = Some(PathBuf::from(val));
                idx += 2;
            }
            "--config" => {
                let Some(val) = items.get(idx + 1) else {
                    return Err("--config requires <PATH>".to_owned());
                };
                if val.is_empty() || val.starts_with('-') {
                    return Err("--config requires a valid <PATH>".to_owned());
                }
                config = Some(PathBuf::from(val));
                idx += 2;
            }
            other => {
                return Err(format!("unknown argument: {other} (run with --help)"));
            }
        }
    }

    if launchd && socket.is_some() {
        return Err("--launchd cannot be combined with --socket".to_owned());
    }

    Ok(CliAction::Serve {
        launchd,
        socket,
        config,
    })
}

fn help_text() -> String {
    format!(
        "{DAEMON_BIN_NAME} {ver}\n\
         Local-first, zero-cloud direct P2P WebRTC room daemon (OwO Room).\n\n\
         USAGE:\n\
         \t{DAEMON_BIN_NAME} [OPTIONS]\n\n\
         OPTIONS:\n\
         \t--launchd             Adopt the launchd-activated control.sock descriptor\n\
         \t--socket <PATH>       Bind control.sock at an explicit AF_UNIX path\n\
         \t--config <PATH>       Load and watch an explicit room.toml config file\n\
         \t-h, --help            Print help information\n\
         \t-V, --version         Print version information\n",
        ver = version(),
    )
}

fn run<I, S, W, E>(args: I, mut out: W, mut err: E) -> ExitCode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    W: Write,
    E: Write,
{
    match parse_args(args) {
        Ok(CliAction::Version) => {
            if writeln!(out, "{DAEMON_BIN_NAME} {}", version()).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Ok(CliAction::Help) => {
            if write!(out, "{}", help_text()).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Ok(CliAction::Serve {
            launchd,
            socket,
            config,
        }) => {
            const { assert!(ZERO_IDLE_PORTS) };
            let _ = set_current_thread_utility_qos();

            let shutdown = Arc::new(AtomicBool::new(false));
            let sig_watcher = match SignalWatcher::start(Arc::clone(&shutdown)) {
                Ok(w) => w,
                Err(sig_err) => {
                    let _ = writeln!(err, "{DAEMON_BIN_NAME}: signal setup failed: {sig_err}");
                    return ExitCode::FAILURE;
                }
            };

            let paths = match RoomPaths::from_env() {
                Ok(p) => p,
                Err(path_err) => {
                    sig_watcher.stop();
                    let _ = writeln!(err, "{DAEMON_BIN_NAME}: path resolution failed: {path_err}");
                    return ExitCode::FAILURE;
                }
            };

            let explicit_socket = socket.is_some();
            let socket_path = match socket {
                Some(explicit) => explicit,
                None => match paths.control_socket_path() {
                    Ok(p) => p,
                    Err(path_err) => {
                        sig_watcher.stop();
                        let _ = writeln!(
                            err,
                            "{DAEMON_BIN_NAME}: control socket path failed: {path_err}"
                        );
                        return ExitCode::FAILURE;
                    }
                },
            };

            let explicit_config = config.is_some();
            let config_path = config.unwrap_or_else(|| paths.config_file());
            let owo_config_path = paths.config_dir().join("owo.toml");
            if let Err(log_err) = owo_roomd::logging::init_room_logger(Some(&owo_config_path), None)
            {
                let _ = writeln!(
                    err,
                    "{DAEMON_BIN_NAME}: structured logger disabled (continuing): {log_err}"
                );
            }
            let owod_socket_path = owo_ctl::resolve_socket_path().ok();

            let mut svc_cfg = RoomServiceConfig::new(socket_path, config_path);
            svc_cfg.launchd = launchd;
            svc_cfg.explicit_socket = explicit_socket;
            svc_cfg.explicit_config = explicit_config;
            svc_cfg.owo_config_path = Some(owo_config_path);
            svc_cfg.owod_socket_path = owod_socket_path;
            svc_cfg.speak_socket_path =
                owo_roomd::speak_watcher::default_speak_control_socket_path();
            svc_cfg.mux_socket_path = owo_roomd::mux_sync::default_mux_control_socket_path();
            svc_cfg.approvals_dir = Some(paths.runtime_dir().join("approvals"));
            svc_cfg.policy_path = Some(paths.config_dir().join("mcp-policy.toml"));

            let result = run_daemon(svc_cfg, Arc::clone(&shutdown), SessionGuard::new());
            sig_watcher.stop();

            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(run_err) => {
                    let _ = writeln!(err, "{DAEMON_BIN_NAME}: error: {run_err}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(msg) => {
            let _ = writeln!(err, "{DAEMON_BIN_NAME}: error: {msg}");
            ExitCode::from(2)
        }
    }
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, OsString> =
        env::args_os().skip(1).map(OsString::into_string).collect();
    match args {
        Ok(utf8_args) => run(utf8_args, io::stdout(), io::stderr()),
        Err(_) => {
            let _ = writeln!(
                io::stderr(),
                "{DAEMON_BIN_NAME}: error: arguments must be valid UTF-8 (run with --help)"
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_help_and_daemon_flags() {
        assert_eq!(parse_args(["--version"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["-V"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["--help"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["-h"]), Ok(CliAction::Help));
        assert_eq!(
            parse_args::<[&str; 0], &str>([]),
            Ok(CliAction::Serve {
                launchd: false,
                socket: None,
                config: None,
            })
        );
        assert_eq!(
            parse_args(["--launchd"]),
            Ok(CliAction::Serve {
                launchd: true,
                socket: None,
                config: None,
            })
        );
        assert_eq!(
            parse_args([
                "--socket",
                "/opt/owo/c.sock",
                "--config",
                "/opt/owo/room.toml"
            ]),
            Ok(CliAction::Serve {
                launchd: false,
                socket: Some(PathBuf::from("/opt/owo/c.sock")),
                config: Some(PathBuf::from("/opt/owo/room.toml")),
            })
        );
    }

    #[test]
    fn rejects_unknown_missing_and_conflicting_arguments() {
        assert!(parse_args(["--unknown"]).is_err());
        assert!(parse_args(["--version", "--help"]).is_err());
        assert!(parse_args(["--socket"]).is_err());
        assert!(parse_args(["--config"]).is_err());
        assert!(parse_args(["--launchd", "--socket", "/opt/owo/c.sock"]).is_err());
    }

    #[test]
    fn run_writes_version_and_help_output() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(["--version"], &mut out, &mut err);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(err.is_empty());
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains(DAEMON_BIN_NAME));
        assert!(text.contains(version()));

        let mut help_out = Vec::new();
        let mut help_err = Vec::new();
        let help_code = run(["--help"], &mut help_out, &mut help_err);
        assert_eq!(help_code, ExitCode::SUCCESS);
        assert!(help_err.is_empty());
        let help_text_out = String::from_utf8_lossy(&help_out);
        assert!(help_text_out.contains("USAGE:"));
        assert!(help_text_out.contains("--launchd"));
        assert!(help_text_out.contains("--socket"));
        assert!(help_text_out.contains("--config"));
    }
}
