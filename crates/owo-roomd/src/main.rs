use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use owo_room_core::{DAEMON_BIN_NAME, ZERO_IDLE_PORTS, version};

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Version,
    Help,
    IdleBootstrap,
}

fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(CliAction::IdleBootstrap);
    };

    if iter.next().is_some() {
        return Err("unexpected extra arguments (run with --help)".to_string());
    }

    match first.as_ref() {
        "--version" | "-V" => Ok(CliAction::Version),
        "--help" | "-h" => Ok(CliAction::Help),
        other => Err(format!("unknown argument: {other} (run with --help)")),
    }
}

fn help_text() -> String {
    format!(
        "{DAEMON_BIN_NAME} {ver}\n\
         Local-first, zero-cloud direct P2P WebRTC room daemon (OwO Room).\n\n\
         USAGE:\n\
         \t{DAEMON_BIN_NAME} [OPTIONS]\n\n\
         OPTIONS:\n\
         \t-h, --help       Print help information\n\
         \t-V, --version    Print version information\n",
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
        Ok(CliAction::IdleBootstrap) => {
            // Zero idle ports invariant: bootstrap binary exits cleanly without binding sockets.
            const { assert!(ZERO_IDLE_PORTS) };
            if writeln!(
                out,
                "{DAEMON_BIN_NAME} {}: idle (zero listening ports bound)",
                version()
            )
            .is_err()
            {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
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
    fn parses_version_and_help_flags() {
        assert_eq!(parse_args(["--version"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["-V"]), Ok(CliAction::Version));
        assert_eq!(parse_args(["--help"]), Ok(CliAction::Help));
        assert_eq!(parse_args(["-h"]), Ok(CliAction::Help));
        assert_eq!(
            parse_args::<[&str; 0], &str>([]),
            Ok(CliAction::IdleBootstrap)
        );
    }

    #[test]
    fn rejects_unknown_and_extra_arguments() {
        assert!(parse_args(["--unknown"]).is_err());
        assert!(parse_args(["--version", "--help"]).is_err());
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
        assert!(String::from_utf8_lossy(&help_out).contains("USAGE:"));
    }
}
