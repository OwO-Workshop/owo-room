//! CLI entrypoint for `libexec/owo-roomd` supporting `--launchd`, `--socket <path>`,
//! `--config <path>`, `--version`, `--help`, and graceful `SIGTERM` / `SIGINT` shutdown.

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use owo_room_core::paths::RoomPaths;
use owo_room_core::{DAEMON_BIN_NAME, ZERO_IDLE_PORTS, version};
use owo_roomd::daemon::{SessionGuard, set_current_thread_utility_qos};
use owo_roomd::service::{RoomServiceConfig, run_daemon};

const SIGNAL_STOP_IDENT: usize = 1;

/// Zero-idle-CPU macOS `kqueue` (`EVFILT_SIGNAL`) waiter for `SIGTERM` and `SIGINT`.
struct SignalWatcher {
    kq: Arc<OwnedFd>,
    handle: Option<JoinHandle<()>>,
}

impl SignalWatcher {
    fn start(shutdown: Arc<AtomicBool>) -> io::Result<Self> {
        // Ignore default disposition so `EVFILT_SIGNAL` receives SIGTERM/SIGINT cleanly.
        for sig in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: `SIG_IGN` is a valid POSIX signal disposition for `SIGTERM`/`SIGINT`.
            if unsafe { libc::signal(sig, libc::SIG_IGN) } == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
        }

        // SAFETY: `kqueue()` takes no pointers and returns a new fd or -1.
        let raw_kq = unsafe { libc::kqueue() };
        if raw_kq < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_kq` is a newly created valid file descriptor.
        let kq = Arc::new(unsafe { OwnedFd::from_raw_fd(raw_kq) });
        // SAFETY: `kq` is a valid open file descriptor.
        if unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }

        let changes = [
            libc::kevent {
                ident: libc::SIGTERM as usize,
                filter: libc::EVFILT_SIGNAL,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
            libc::kevent {
                ident: libc::SIGINT as usize,
                filter: libc::EVFILT_SIGNAL,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
            libc::kevent {
                ident: SIGNAL_STOP_IDENT,
                filter: libc::EVFILT_USER,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
        ];

        // SAFETY: `changes` is a valid slice of kevent structs and `kq` is open.
        if unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                changes.as_ptr(),
                changes.len() as libc::c_int,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }

        let kq_worker = Arc::clone(&kq);
        let handle = thread::Builder::new()
            .name("owo-room-signal-kqueue".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                let mut ev = libc::kevent {
                    ident: 0,
                    filter: 0,
                    flags: 0,
                    fflags: 0,
                    data: 0,
                    udata: std::ptr::null_mut(),
                };
                loop {
                    // Pure blocking kernel wait (0% idle CPU, zero polling).
                    // SAFETY: `ev` is a valid mutable stack kevent and `kq_worker` is open.
                    let n = unsafe {
                        libc::kevent(
                            kq_worker.as_raw_fd(),
                            std::ptr::null(),
                            0,
                            &raw mut ev,
                            1,
                            std::ptr::null(),
                        )
                    };
                    if n < 0 {
                        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        break;
                    }
                    if n == 0 {
                        continue;
                    }
                    if ev.filter == libc::EVFILT_SIGNAL {
                        shutdown.store(true, Ordering::Release);
                        break;
                    }
                    if ev.filter == libc::EVFILT_USER && ev.ident == SIGNAL_STOP_IDENT {
                        break;
                    }
                }
            })?;

        Ok(Self {
            kq,
            handle: Some(handle),
        })
    }

    fn stop(mut self) {
        let trigger = libc::kevent {
            ident: SIGNAL_STOP_IDENT,
            filter: libc::EVFILT_USER,
            flags: 0,
            fflags: libc::NOTE_TRIGGER,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: `trigger` is a valid stack kevent and `self.kq` is open.
        unsafe {
            let _ = libc::kevent(
                self.kq.as_raw_fd(),
                &raw const trigger,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            );
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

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
            let owod_socket_path = owo_ctl::resolve_socket_path().ok();

            let mut svc_cfg = RoomServiceConfig::new(socket_path, config_path);
            svc_cfg.launchd = launchd;
            svc_cfg.explicit_socket = explicit_socket;
            svc_cfg.explicit_config = explicit_config;
            svc_cfg.owod_socket_path = owod_socket_path;
            svc_cfg.speak_socket_path =
                owo_roomd::speak_watcher::default_speak_control_socket_path();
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
