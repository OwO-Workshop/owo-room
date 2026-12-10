//! Structured JSONL logging (`~/Library/Logs/OwO/room.jsonl`), `ADR-0002` redaction,
//! and live `[logging]` level reload (`owod` `logging.changed` + standalone `kqueue`
//! `owo.toml` fallback) for `owo-roomd` (`policies/logging.md`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use owo_ctl::{
    DEFAULT_MAX_FILE_MB, DEFAULT_MAX_ROTATED_FILES, DirWatcher, LogContext, LogLevel, LoggerConfig,
    OwoLogger, REDACTED, redact_fields,
};
use owo_room_core::SERVICE_ID;
use owo_room_core::paths::open_dir_nofollow;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::daemon::set_current_thread_utility_qos;

const MAX_OWO_TOML_BYTES: u64 = 64 * 1024;
const WATCH_WAIT_TIMEOUT: Duration = Duration::from_millis(50);
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(2);
const MAX_DEBOUNCE_ITERS: usize = 10;

static LOG_IO_WARNED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Default, Deserialize)]
struct OwoHubConfigPartial {
    #[serde(default)]
    logging: OwoHubLoggingSection,
}

/// Subset of `~/.config/owo/owo.toml`'s `[logging]` table relevant to `owo-roomd`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct OwoHubLoggingSection {
    /// Global default level (`trace | debug | info | warn | error | off`).
    pub level: Option<String>,
    /// Per-service level overrides (`logging.services.<id>`).
    #[serde(default)]
    pub services: BTreeMap<String, String>,
    /// Maximum active JSONL file size in MiB (`1..=256`).
    pub max_file_mb: Option<u64>,
    /// Maximum rotated JSONL files retained (`1..=32`).
    pub max_rotated_files: Option<usize>,
}

/// Parses the `[logging]` section from an `owo.toml` document (ignoring other hub sections).
pub fn parse_owo_logging_toml(raw: &str) -> Result<OwoHubLoggingSection, toml::de::Error> {
    let parsed: OwoHubConfigPartial = toml::from_str(raw)?;
    Ok(parsed.logging)
}

/// Loads `[logging]` from `owo.toml` with symlink and size hardening.
///
/// Returns `None` if the file is missing, is a symlink, exceeds 64 KiB, or fails TOML parsing.
#[must_use]
pub fn load_owo_logging_section(path: &Path) -> Option<OwoHubLoggingSection> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_OWO_TOML_BYTES {
        return None;
    }
    let mut raw = String::new();
    file.take(MAX_OWO_TOML_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    parse_owo_logging_toml(&raw).ok()
}

/// Resolves the configured log level for `room` from `[logging]` (`logging.services.room`
/// > `logging.level` > `info`). `OWO_LOG` precedence is enforced by [`OwoLogger::effective_level`].
#[must_use]
pub fn resolve_room_log_level(section: &OwoHubLoggingSection) -> LogLevel {
    if let Some(svc_level) = section
        .services
        .get(SERVICE_ID)
        .and_then(|raw| LogLevel::from_str(raw).ok())
    {
        return svc_level;
    }
    section
        .level
        .as_deref()
        .and_then(|raw| LogLevel::from_str(raw).ok())
        .unwrap_or(LogLevel::Info)
}

/// Resolves the `room` log level from an `owod` `StateTable` (`control`/`logging`) or
/// `logging.changed` event JSON payload.
///
/// Returns `None` if neither `services.room` nor `level` carries a valid [`LogLevel`].
#[must_use]
pub fn resolve_room_log_level_from_json(payload: &Map<String, Value>) -> Option<LogLevel> {
    if let Some(svc_level) = payload
        .get("services")
        .and_then(Value::as_object)
        .and_then(|services| services.get(SERVICE_ID))
        .and_then(Value::as_str)
        .and_then(|raw| LogLevel::from_str(raw).ok())
    {
        return Some(svc_level);
    }
    payload
        .get("level")
        .and_then(Value::as_str)
        .and_then(|raw| LogLevel::from_str(raw).ok())
}

/// Builds a standalone [`OwoLogger`] for `room`, loading initial `[logging]` settings from
/// `owo_toml_path` when present.
pub fn build_room_logger(
    owo_toml_path: Option<&Path>,
    log_dir: Option<PathBuf>,
    env_override: Option<LogLevel>,
) -> io::Result<OwoLogger> {
    let section = owo_toml_path
        .and_then(load_owo_logging_section)
        .unwrap_or_default();
    let mut cfg = LoggerConfig::for_service(SERVICE_ID);
    cfg.level = resolve_room_log_level(&section);
    cfg.log_dir = log_dir;
    cfg.env_override = env_override;
    cfg = cfg
        .with_max_file_mb(section.max_file_mb.unwrap_or(DEFAULT_MAX_FILE_MB))
        .with_max_rotated_files(
            section
                .max_rotated_files
                .unwrap_or(DEFAULT_MAX_ROTATED_FILES),
        );
    OwoLogger::new(cfg)
}

/// Initializes the process-wide [`OwoLogger`] for `room` (`~/Library/Logs/OwO/room.jsonl`).
pub fn init_room_logger(
    owo_toml_path: Option<&Path>,
    log_dir: Option<PathBuf>,
) -> io::Result<&'static OwoLogger> {
    let section = owo_toml_path
        .and_then(load_owo_logging_section)
        .unwrap_or_default();
    let mut cfg = LoggerConfig::for_service(SERVICE_ID);
    cfg.level = resolve_room_log_level(&section);
    cfg.log_dir = log_dir;
    cfg = cfg
        .with_max_file_mb(section.max_file_mb.unwrap_or(DEFAULT_MAX_FILE_MB))
        .with_max_rotated_files(
            section
                .max_rotated_files
                .unwrap_or(DEFAULT_MAX_ROTATED_FILES),
        );
    OwoLogger::init_global(cfg)
}

/// Applies `ADR-0002` redaction plus room-specific scrubbing (room tokens, BYO TURN fields,
/// raw SDP/PTY data, and `#<payload>` join URL fragments).
#[must_use]
pub fn scrub_room_fields(fields: Map<String, Value>) -> Map<String, Value> {
    let base = redact_fields(fields);
    base.into_iter()
        .map(|(k, v)| {
            if is_room_sensitive_key(&k) {
                (k, Value::String(REDACTED.to_owned()))
            } else {
                (k, scrub_room_value(v))
            }
        })
        .collect()
}

fn is_room_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const ROOM_SENSITIVE_KEYS: &[&str] = &[
        "join_fragment",
        "join_url",
        "sdp",
        "ice_candidate",
        "pty_data",
        "pty_output",
        "stdin",
        "turn_username",
        "turn_secret",
    ];
    ROOM_SENSITIVE_KEYS
        .iter()
        .any(|needle| lower.contains(needle))
}

fn scrub_room_value(val: Value) -> Value {
    match val {
        Value::String(s) => Value::String(scrub_url_fragment(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(scrub_room_value).collect()),
        Value::Object(map) => Value::Object(scrub_room_fields(map)),
        other => other,
    }
}

fn scrub_url_fragment(input: &str) -> String {
    if (input.contains("://") || input.starts_with("owo:"))
        && let Some((prefix, _fragment)) = input.split_once('#')
    {
        return format!("{prefix}#{REDACTED}");
    }
    input.to_owned()
}

/// Emits a structured JSONL record to `logger` with room-level `ADR-0002` scrubbing.
///
/// On sink I/O or permission failure, emits a single warning to `stderr` and keeps running.
pub fn emit_with_logger(
    logger: &OwoLogger,
    level: LogLevel,
    target: &str,
    event: &str,
    ctx: LogContext<'_>,
    fields: Map<String, Value>,
) {
    if !logger.is_enabled(level) {
        return;
    }
    if let Err(err) = logger.emit(level, target, event, ctx, scrub_room_fields(fields))
        && !LOG_IO_WARNED.swap(true, Ordering::Relaxed)
    {
        eprintln!("owo-roomd: structured log sink unavailable (continuing): {err}");
    }
}

/// Emits a structured JSONL record to the global `room` [`OwoLogger`] if initialized.
pub fn emit_room_log(
    level: LogLevel,
    target: &str,
    event: &str,
    ctx: LogContext<'_>,
    fields: Map<String, Value>,
) {
    if let Some(logger) = OwoLogger::global() {
        emit_with_logger(logger, level, target, event, ctx, fields);
    }
}

/// Updates the global `room` logger's runtime level and logs the reload at `debug`.
pub fn apply_logging_level(level: LogLevel, source: &str) {
    if let Some(logger) = OwoLogger::global() {
        apply_logging_level_to(logger, level, source);
    }
}

/// Updates `logger`'s runtime level and emits `logging.reloaded` at `debug`.
pub fn apply_logging_level_to(logger: &OwoLogger, level: LogLevel, source: &str) {
    let previous = logger.level();
    logger.set_level(level);
    let mut fields = Map::new();
    fields.insert(
        "previous_level".to_owned(),
        Value::String(previous.as_str().to_owned()),
    );
    fields.insert("level".to_owned(), Value::String(level.as_str().to_owned()));
    fields.insert(
        "effective_level".to_owned(),
        Value::String(logger.effective_level().as_str().to_owned()),
    );
    fields.insert("source".to_owned(), Value::String(source.to_owned()));
    emit_with_logger(
        logger,
        LogLevel::Debug,
        "room::logging",
        "logging.reloaded",
        LogContext::default(),
        fields,
    );
}

/// Applies an `owod` `logging.changed` or `control`/`logging` JSON payload to `logger`.
pub fn apply_logging_payload_to(
    logger: &OwoLogger,
    payload: &Map<String, Value>,
    source: &str,
) -> Option<LogLevel> {
    let level = resolve_room_log_level_from_json(payload)?;
    apply_logging_level_to(logger, level, source);
    Some(level)
}

/// Applies an `owod` `logging.changed` or `control`/`logging` JSON payload to the global logger.
pub fn apply_logging_payload(payload: &Map<String, Value>, source: &str) -> Option<LogLevel> {
    let level = resolve_room_log_level_from_json(payload)?;
    apply_logging_level(level, source);
    Some(level)
}

/// Standalone `kqueue` (`DirWatcher`) watcher for `~/.config/owo/owo.toml`'s `[logging]`
/// section when `owod` is not running (Pillar 1 standalone-first).
pub struct LoggingConfigWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

enum LoggerTarget {
    Global,
    Owned(Arc<OwoLogger>),
}

impl LoggerTarget {
    fn apply(&self, level: LogLevel) {
        match self {
            Self::Global => apply_logging_level(level, "owo_toml_kqueue"),
            Self::Owned(logger) => apply_logging_level_to(logger, level, "owo_toml_kqueue"),
        }
    }
}

impl LoggingConfigWatcher {
    /// Starts watching `owo_toml_path` and updating [`OwoLogger::global()`] on `[logging]` edits.
    pub fn start(owo_toml_path: PathBuf) -> io::Result<Self> {
        Self::start_inner(owo_toml_path, LoggerTarget::Global)
    }

    /// Starts watching `owo_toml_path` and updating `logger` directly (used by unit tests).
    pub fn start_for_logger(owo_toml_path: PathBuf, logger: Arc<OwoLogger>) -> io::Result<Self> {
        Self::start_inner(owo_toml_path, LoggerTarget::Owned(logger))
    }

    fn start_inner(owo_toml_path: PathBuf, target: LoggerTarget) -> io::Result<Self> {
        let parent = owo_toml_path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "owo.toml path has no parent directory",
            )
        })?;
        open_dir_nofollow(parent)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err.to_string()))?;
        let dir_watcher = DirWatcher::new(parent)
            .map_err(|err| io::Error::other(format!("DirWatcher::new failed: {err}")))?;

        let initial_fp = file_fingerprint(&owo_toml_path);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("owo-room-log-watch".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                watch_owo_logging_loop(
                    dir_watcher,
                    &owo_toml_path,
                    initial_fp,
                    &target,
                    &stop_thread,
                );
            })?;

        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// Signals the watcher thread to stop and joins it.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LoggingConfigWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn watch_owo_logging_loop(
    mut dir_watcher: DirWatcher,
    owo_toml_path: &Path,
    initial_fp: Option<FileFingerprint>,
    target: &LoggerTarget,
    stop: &AtomicBool,
) {
    let mut last_fp = initial_fp;
    while !stop.load(Ordering::Acquire) {
        match dir_watcher.wait_change(WATCH_WAIT_TIMEOUT) {
            Ok(true) => {
                for _ in 0..MAX_DEBOUNCE_ITERS {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    match dir_watcher.wait_change(DEBOUNCE_WINDOW) {
                        Ok(true) => continue,
                        Ok(false) | Err(_) => break,
                    }
                }
            }
            Ok(false) => {}
            Err(_) => {
                if stop.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        let current_fp = file_fingerprint(owo_toml_path);
        if current_fp == last_fp {
            continue;
        }
        last_fp = current_fp;
        if let Some(section) = load_owo_logging_section(owo_toml_path) {
            target.apply(resolve_room_log_level(&section));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    is_symlink: bool,
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some(FileFingerprint {
        ino: meta.ino(),
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        is_symlink: meta.file_type().is_symlink(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    static LOG_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> io::Result<Self> {
            let seq = LOG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::var_os("OWO_TEST_TMPDIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let dir = root.join(format!(
                "owo-room-log-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn precedence_owo_log_over_service_over_global_over_default()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("precedence")?;
        let owo_toml = dir.path().join("owo.toml");

        // 1. Missing owo.toml -> defaults to Info.
        let logger_default =
            build_room_logger(Some(&owo_toml), Some(dir.path().join("logs")), None)?;
        assert_eq!(logger_default.level(), LogLevel::Info);
        assert_eq!(logger_default.effective_level(), LogLevel::Info);

        // 2. Global logging.level = "warn" applies when services.room is absent.
        fs::write(
            &owo_toml,
            "schema_version = 1\n[logging]\nlevel = \"warn\"\n",
        )?;
        let logger_global =
            build_room_logger(Some(&owo_toml), Some(dir.path().join("logs")), None)?;
        assert_eq!(logger_global.level(), LogLevel::Warn);
        assert_eq!(logger_global.effective_level(), LogLevel::Warn);

        // 3. logging.services.room overrides logging.level.
        fs::write(
            &owo_toml,
            "schema_version = 1\n[logging]\nlevel = \"warn\"\n[logging.services]\nroom = \"debug\"\n",
        )?;
        let logger_svc = build_room_logger(Some(&owo_toml), Some(dir.path().join("logs")), None)?;
        assert_eq!(logger_svc.level(), LogLevel::Debug);
        assert_eq!(logger_svc.effective_level(), LogLevel::Debug);

        // 4. OWO_LOG env_override beats logging.services.room.
        let logger_env = build_room_logger(
            Some(&owo_toml),
            Some(dir.path().join("logs")),
            Some(LogLevel::Trace),
        )?;
        assert_eq!(logger_env.level(), LogLevel::Debug);
        assert_eq!(logger_env.effective_level(), LogLevel::Trace);
        Ok(())
    }

    #[test]
    fn emits_room_jsonl_with_0700_dir_0600_file_and_redacts_secrets()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("redact")?;
        let log_dir = dir.path().join("logs");
        let logger = build_room_logger(None, Some(log_dir.clone()), None)?;
        logger.set_level(LogLevel::Trace);

        let mut fields = Map::new();
        fields.insert("peer_id".to_owned(), Value::String("peer_abc".to_owned()));
        fields.insert(
            "capability_token".to_owned(),
            Value::String("cap_secret_xyz".to_owned()),
        );
        fields.insert(
            "host_seat_token".to_owned(),
            Value::String("host_secret_xyz".to_owned()),
        );
        fields.insert(
            "session_token".to_owned(),
            Value::String("sess_secret_xyz".to_owned()),
        );
        fields.insert(
            "turn_credential".to_owned(),
            Value::String("turn_pass_999".to_owned()),
        );
        fields.insert(
            "private_key".to_owned(),
            Value::String("ed25519_key_material".to_owned()),
        );
        fields.insert(
            "join_link".to_owned(),
            Value::String("https://owoworkshop.dev/room/rm_123#secret_payload_frag".to_owned()),
        );
        fields.insert(
            "pty_data".to_owned(),
            Value::String("echo my-secret-password".to_owned()),
        );
        fields.insert(
            "sdp".to_owned(),
            Value::String("v=0\r\na=ice-pwd:abc".to_owned()),
        );

        emit_with_logger(
            &logger,
            LogLevel::Trace,
            "room::signaling",
            "peer.admitted",
            LogContext {
                session_id: Some("rm_123"),
                request_id: Some("req_1"),
            },
            fields,
        );

        let log_path = log_dir.join("room.jsonl");
        assert!(log_path.exists());
        assert_eq!(fs::metadata(&log_dir)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&log_path)?.permissions().mode() & 0o777, 0o600);

        let raw = fs::read_to_string(&log_path)?;
        for forbidden in [
            "cap_secret_xyz",
            "host_secret_xyz",
            "sess_secret_xyz",
            "turn_pass_999",
            "ed25519_key_material",
            "secret_payload_frag",
            "my-secret-password",
            "ice-pwd:abc",
        ] {
            assert!(
                !raw.contains(forbidden),
                "ADR-0002 violation: room.jsonl leaked {forbidden:?}"
            );
        }

        let record: Value = serde_json::from_str(raw.trim())?;
        assert_eq!(record["service"], "room");
        assert_eq!(record["level"], "trace");
        assert_eq!(record["target"], "room::signaling");
        assert_eq!(record["event"], "peer.admitted");
        assert_eq!(record["session_id"], "rm_123");
        assert_eq!(record["fields"]["peer_id"], "peer_abc");
        assert_eq!(record["fields"]["capability_token"], REDACTED);
        assert_eq!(record["fields"]["turn_credential"], REDACTED);
        assert_eq!(record["fields"]["pty_data"], REDACTED);
        assert_eq!(
            record["fields"]["join_link"],
            "https://owoworkshop.dev/room/rm_123#[REDACTED]"
        );
        Ok(())
    }

    #[test]
    fn kqueue_watcher_reloads_level_live_on_atomic_owo_toml_rename()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("kqueue-reload")?;
        let owo_toml = dir.path().join("owo.toml");
        let log_dir = dir.path().join("logs");

        fs::write(
            &owo_toml,
            "schema_version = 1\n[logging]\nlevel = \"info\"\n",
        )?;
        let logger = Arc::new(build_room_logger(Some(&owo_toml), Some(log_dir), None)?);
        assert_eq!(logger.level(), LogLevel::Info);

        let watcher =
            LoggingConfigWatcher::start_for_logger(owo_toml.clone(), Arc::clone(&logger))?;

        // Atomic rename to set logging.services.room = "debug".
        let tmp = dir.path().join("owo.toml.tmp");
        fs::write(
            &tmp,
            "schema_version = 1\n[logging]\nlevel = \"warn\"\n[logging.services]\nroom = \"debug\"\n",
        )?;
        fs::rename(&tmp, &owo_toml)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while logger.level() != LogLevel::Debug && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(logger.level(), LogLevel::Debug);

        watcher.stop();
        Ok(())
    }

    #[test]
    fn resolves_owod_json_logging_payloads() {
        let mut payload = Map::new();
        payload.insert("level".to_owned(), Value::String("warn".to_owned()));
        assert_eq!(
            resolve_room_log_level_from_json(&payload),
            Some(LogLevel::Warn)
        );

        let mut services = Map::new();
        services.insert("room".to_owned(), Value::String("trace".to_owned()));
        payload.insert("services".to_owned(), Value::Object(services));
        assert_eq!(
            resolve_room_log_level_from_json(&payload),
            Some(LogLevel::Trace)
        );

        let empty = Map::new();
        assert_eq!(resolve_room_log_level_from_json(&empty), None);
    }
}
