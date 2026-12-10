//! Lean, zero-new-dependency structured JSONL logger for OwO Rust products
//! (`policies/logging.md`, `ADR-0002`).
//!
//! Features:
//! - Canonical [`LogLevel`] (`Trace | Debug | Info | Warn | Error | Off`)
//! - Lock-free [`AtomicU8`] runtime level filter with hot-reload [`OwoLogger::set_level`]
//! - `OWO_LOG` environment override (`OWO_LOG=debug` or `OWO_LOG=mux=trace,owod=debug`)
//! - Hardened `0700` directory + `0600` `O_NOFOLLOW` JSONL files at
//!   `~/Library/Logs/OwO/<service>.jsonl` with size-based rotation
//! - Built-in `ADR-0002` key and value redaction

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::model::is_valid_service_id;

/// Replacement string emitted when `ADR-0002` redaction scrubs a field or value.
pub const REDACTED: &str = "[REDACTED]";

/// Default maximum size per active JSONL file in MiB (`policies/logging.md` §2.1).
pub const DEFAULT_MAX_FILE_MB: u64 = 10;

/// Minimum allowed `max_file_mb` (`schemas/v1/owo.schema.json`).
pub const MIN_MAX_FILE_MB: u64 = 1;

/// Maximum allowed `max_file_mb` (`schemas/v1/owo.schema.json`).
pub const MAX_MAX_FILE_MB: u64 = 256;

/// Default maximum number of rotated JSONL files retained per service.
pub const DEFAULT_MAX_ROTATED_FILES: usize = 5;

/// Minimum allowed `max_rotated_files` (`schemas/v1/owo.schema.json`).
pub const MIN_MAX_ROTATED_FILES: usize = 1;

/// Maximum allowed `max_rotated_files` (`schemas/v1/owo.schema.json`).
pub const MAX_MAX_ROTATED_FILES: usize = 32;

/// Canonical OwO structured logging levels (`policies/logging.md` §1).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum LogLevel {
    Trace = 0,
    Debug = 1,
    #[default]
    Info = 2,
    Warn = 3,
    Error = 4,
    Off = 5,
}

impl LogLevel {
    /// Canonical lowercase string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Off => "off",
        }
    }

    /// Convert a raw `u8` (from `AtomicU8`) back to a [`LogLevel`], defaulting to `Info`.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Trace,
            1 => Self::Debug,
            2 => Self::Info,
            3 => Self::Warn,
            4 => Self::Error,
            5 => Self::Off,
            _ => Self::Info,
        }
    }

    /// Returns `true` when a logger configured at `self` should emit a record at `record_level`.
    #[must_use]
    pub const fn allows(self, record_level: Self) -> bool {
        (self as u8) < (Self::Off as u8)
            && (record_level as u8) < (Self::Off as u8)
            && (record_level as u8) >= (self as u8)
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "trace" => Ok(Self::Trace),
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            "off" => Ok(Self::Off),
            other => Err(format!("invalid OwO log level: {other:?}")),
        }
    }
}

/// Configuration used to construct an [`OwoLogger`].
#[derive(Debug, Clone)]
pub struct LoggerConfig {
    /// Canonical service ID (`^[a-z0-9][a-z0-9_-]{0,31}$`).
    pub service: String,
    /// Initial configured level (from `owo.toml` `[logging]`; defaults to `Info`).
    pub level: LogLevel,
    /// Optional explicit log directory override (defaults to `~/Library/Logs/OwO`).
    pub log_dir: Option<PathBuf>,
    /// Maximum size in bytes before rotating `<service>.jsonl`.
    pub max_file_bytes: u64,
    /// Maximum number of rotated files retained (`1..=32`).
    pub max_rotated_files: usize,
    /// Optional `OWO_LOG` environment value override (defaults to reading `std::env::var("OWO_LOG")`).
    pub env_override: Option<LogLevel>,
}

impl LoggerConfig {
    /// Construct a default configuration for `service` reading `OWO_LOG` from the environment.
    #[must_use]
    pub fn for_service(service: impl Into<String>) -> Self {
        let service = service.into();
        let env_override = std::env::var("OWO_LOG")
            .ok()
            .and_then(|raw| parse_owo_log_env(&raw, &service));
        Self {
            service,
            level: LogLevel::Info,
            log_dir: None,
            max_file_bytes: DEFAULT_MAX_FILE_MB * 1024 * 1024,
            max_rotated_files: DEFAULT_MAX_ROTATED_FILES,
            env_override,
        }
    }

    /// Set the rotation threshold in MiB, clamped to `1..=256`.
    #[must_use]
    pub fn with_max_file_mb(mut self, mb: u64) -> Self {
        let clamped = mb.clamp(MIN_MAX_FILE_MB, MAX_MAX_FILE_MB);
        self.max_file_bytes = clamped * 1024 * 1024;
        self
    }

    /// Set the number of retained rotated files, clamped to `1..=32`.
    #[must_use]
    pub fn with_max_rotated_files(mut self, count: usize) -> Self {
        self.max_rotated_files = count.clamp(MIN_MAX_ROTATED_FILES, MAX_MAX_ROTATED_FILES);
        self
    }
}

/// Optional correlation IDs attached to a structured log record.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogContext<'a> {
    pub session_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
}

#[derive(Serialize)]
struct LogRecord<'a> {
    ts: String,
    level: LogLevel,
    service: &'a str,
    target: &'a str,
    event: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
    fields: Map<String, Value>,
}

/// Thread-safe, lock-free-filtered JSONL logger backed by `~/Library/Logs/OwO/<service>.jsonl`.
pub struct OwoLogger {
    service: String,
    level: AtomicU8,
    env_override: Option<LogLevel>,
    log_dir: PathBuf,
    max_file_bytes: u64,
    max_rotated_files: usize,
    sink_lock: Mutex<()>,
}

static GLOBAL_LOGGER: OnceLock<OwoLogger> = OnceLock::new();

impl OwoLogger {
    /// Create a new [`OwoLogger`], validating the service ID and resolving the log directory.
    pub fn new(config: LoggerConfig) -> io::Result<Self> {
        if !is_valid_service_id(&config.service) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid OwO logging service ID: {:?}", config.service),
            ));
        }
        let log_dir = match config.log_dir {
            Some(dir) => dir,
            None => default_log_dir().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "unable to resolve HOME for ~/Library/Logs/OwO",
                )
            })?,
        };
        let max_file_bytes = config.max_file_bytes.max(1);
        let max_rotated_files = config
            .max_rotated_files
            .clamp(MIN_MAX_ROTATED_FILES, MAX_MAX_ROTATED_FILES);
        Ok(Self {
            service: config.service,
            level: AtomicU8::new(config.level as u8),
            env_override: config.env_override,
            log_dir,
            max_file_bytes,
            max_rotated_files,
            sink_lock: Mutex::new(()),
        })
    }

    /// Initialize the process-wide singleton logger (first call wins).
    pub fn init_global(config: LoggerConfig) -> io::Result<&'static Self> {
        let logger = Self::new(config)?;
        let _ = GLOBAL_LOGGER.set(logger);
        GLOBAL_LOGGER.get().ok_or_else(|| {
            io::Error::other("global OwO logger initialization failed unexpectedly")
        })
    }

    /// Access the process-wide singleton logger if initialized.
    #[must_use]
    pub fn global() -> Option<&'static Self> {
        GLOBAL_LOGGER.get()
    }

    /// Return the configured (hot-reloadable) log level.
    #[must_use]
    pub fn level(&self) -> LogLevel {
        LogLevel::from_u8(self.level.load(Ordering::Relaxed))
    }

    /// Return the effective log level (`OWO_LOG` override takes precedence over configured level).
    #[must_use]
    pub fn effective_level(&self) -> LogLevel {
        self.env_override.unwrap_or_else(|| self.level())
    }

    /// Atomically update the runtime log level (called on `owod` `config.changed` / `state.publish`
    /// or `owo-config-core` `kqueue` hot reload).
    pub fn set_level(&self, level: LogLevel) {
        self.level.store(level as u8, Ordering::Relaxed);
    }

    /// Return the canonical service ID owned by this logger.
    #[must_use]
    pub fn service(&self) -> &str {
        &self.service
    }

    /// Return the active JSONL log file path (`<log_dir>/<service>.jsonl`).
    #[must_use]
    pub fn log_path(&self) -> PathBuf {
        self.log_dir.join(format!("{}.jsonl", self.service))
    }

    /// Check whether a record at `record_level` would be emitted (lock-free fast path).
    #[must_use]
    pub fn is_enabled(&self, record_level: LogLevel) -> bool {
        self.effective_level().allows(record_level)
    }

    /// Emit a structured JSONL log record if `level` passes the active filter.
    ///
    /// Performs `ADR-0002` redaction on `fields` before serialization. Never panics.
    pub fn emit(
        &self,
        level: LogLevel,
        target: &str,
        event: &str,
        ctx: LogContext<'_>,
        fields: Map<String, Value>,
    ) -> io::Result<()> {
        if !self.is_enabled(level) {
            return Ok(());
        }
        let line = format_record_line(
            SystemTime::now(),
            level,
            &self.service,
            target,
            event,
            ctx,
            fields,
        )?;
        self.write_line(line.as_bytes())
    }

    /// Convenience helper for emitting a record without correlation IDs.
    pub fn log(
        &self,
        level: LogLevel,
        target: &str,
        event: &str,
        fields: Map<String, Value>,
    ) -> io::Result<()> {
        self.emit(level, target, event, LogContext::default(), fields)
    }

    fn write_line(&self, line: &[u8]) -> io::Result<()> {
        let _guard = self
            .sink_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ensure_log_dir(&self.log_dir)?;
        let path = self.log_path();
        let mut file = open_log_file(&path)?;
        let current_len = file.metadata()?.len();
        if current_len > 0 && current_len.saturating_add(line.len() as u64) > self.max_file_bytes {
            drop(file);
            rotate_log_files(&path, self.max_rotated_files)?;
            file = open_log_file(&path)?;
        }
        file.write_all(line)?;
        file.flush()
    }
}

/// Resolve the default canonical OwO log directory (`~/Library/Logs/OwO`).
#[must_use]
pub fn default_log_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library").join("Logs").join("OwO"))
}

/// Parse an `OWO_LOG` environment directive for `service`.
///
/// Accepts either a bare level (`"debug"`) or comma-separated directives
/// (`"info,mux=trace,owod=debug"`). An exact `<service>=<level>` directive takes
/// precedence over a bare fallback level.
#[must_use]
pub fn parse_owo_log_env(raw: &str, service: &str) -> Option<LogLevel> {
    let mut fallback: Option<LogLevel> = None;
    let mut specific: Option<LogLevel> = None;
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((svc, lvl)) = trimmed.split_once('=') {
            if svc.trim().eq_ignore_ascii_case(service)
                && let Ok(parsed) = LogLevel::from_str(lvl)
            {
                specific = Some(parsed);
            }
        } else if let Ok(parsed) = LogLevel::from_str(trimmed) {
            fallback = Some(parsed);
        }
    }
    specific.or(fallback)
}

/// Redact sensitive keys and values recursively per `ADR-0002` (`policies/logging.md` §4).
#[must_use]
pub fn redact_fields(fields: Map<String, Value>) -> Map<String, Value> {
    fields
        .into_iter()
        .map(|(k, v)| {
            if is_sensitive_key(&k) {
                (k, Value::String(REDACTED.to_owned()))
            } else {
                (k, redact_value(v))
            }
        })
        .collect()
}

fn redact_value(val: Value) -> Value {
    match val {
        Value::String(s) => {
            if is_sensitive_value(&s) {
                Value::String(REDACTED.to_owned())
            } else {
                Value::String(s)
            }
        }
        Value::Array(items) => Value::Array(items.into_iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(redact_fields(map)),
        other => other,
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const SENSITIVE_KEYS: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "authorization",
        "api_key",
        "apikey",
        "access_code",
        "clipboard",
        "transcript",
        "raw_text",
        "characters",
        "private_key",
        "cookie",
    ];
    SENSITIVE_KEYS.iter().any(|needle| lower.contains(needle))
}

fn is_sensitive_value(val: &str) -> bool {
    const SENSITIVE_PREFIXES: &[&str] = &[
        "-----BEGIN ",
        "ghp_",
        "gho_",
        "sk-ant-",
        "sk-proj-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "Bearer ",
    ];
    SENSITIVE_PREFIXES
        .iter()
        .any(|needle| val.contains(needle))
}

fn format_record_line(
    now: SystemTime,
    level: LogLevel,
    service: &str,
    target: &str,
    event: &str,
    ctx: LogContext<'_>,
    fields: Map<String, Value>,
) -> io::Result<String> {
    let record = LogRecord {
        ts: format_rfc3339_utc(now),
        level,
        service,
        target,
        event,
        session_id: ctx.session_id,
        request_id: ctx.request_id,
        fields: redact_fields(fields),
    };
    let mut json = serde_json::to_string(&record)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    json.push('\n');
    Ok(json)
}

/// Format a [`SystemTime`] as an RFC 3339 UTC timestamp with millisecond precision
/// (`YYYY-MM-DDTHH:MM:SS.mmmZ`) without external date crates.
#[must_use]
pub fn format_rfc3339_utc(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> `(Y, M, D)`).
const fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn current_euid() -> u32 {
    // SAFETY: `geteuid()` is a standard, thread-safe POSIX syscall with no preconditions.
    unsafe { libc::geteuid() }
}

fn ensure_log_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing symlink log directory: {}", dir.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("log path is not a directory: {}", dir.display()),
                ));
            }
            if meta.uid() != current_euid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("log directory not owned by current user: {}", dir.display()),
                ));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o022 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing group/world-writable log directory ({mode:04o}): {}",
                        dir.display()
                    ),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("log target is not a regular file: {}", path.display()),
        ));
    }
    if meta.uid() != current_euid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("log file not owned by current user: {}", path.display()),
        ));
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

fn rotate_log_files(base: &Path, max_rotated_files: usize) -> io::Result<()> {
    let oldest = rotated_path(base, max_rotated_files);
    if oldest.exists() {
        fs::remove_file(&oldest)?;
    }
    for idx in (1..max_rotated_files).rev() {
        let src = rotated_path(base, idx);
        let dst = rotated_path(base, idx + 1);
        if src.exists() {
            fs::rename(&src, &dst)?;
        }
    }
    let first = rotated_path(base, 1);
    if base.exists() {
        fs::rename(base, &first)?;
        let _ = fs::set_permissions(&first, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    fn temp_test_dir(tag: &str) -> io::Result<PathBuf> {
        let root = std::env::var_os("OWO_TEST_TMPDIR")
            .or_else(|| std::env::var_os("TMPDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let uniq = format!(
            "owo-ctl-log-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let dir = root.join(uniq);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        Ok(dir)
    }

    #[test]
    fn log_level_ordering_and_filtering() {
        assert!(LogLevel::Trace.allows(LogLevel::Trace));
        assert!(LogLevel::Info.allows(LogLevel::Info));
        assert!(LogLevel::Info.allows(LogLevel::Warn));
        assert!(LogLevel::Info.allows(LogLevel::Error));
        assert!(!LogLevel::Info.allows(LogLevel::Debug));
        assert!(!LogLevel::Info.allows(LogLevel::Trace));
        assert!(!LogLevel::Off.allows(LogLevel::Error));
        assert!(!LogLevel::Trace.allows(LogLevel::Off));
        assert_eq!(LogLevel::from_str("DEBUG"), Ok(LogLevel::Debug));
        assert!(LogLevel::from_str("verbose").is_err());
    }

    #[test]
    fn parse_owo_log_env_precedence() {
        assert_eq!(parse_owo_log_env("debug", "mux"), Some(LogLevel::Debug));
        assert_eq!(
            parse_owo_log_env("info,mux=trace,owod=warn", "mux"),
            Some(LogLevel::Trace)
        );
        assert_eq!(
            parse_owo_log_env("info,mux=trace,owod=warn", "speak"),
            Some(LogLevel::Info)
        );
        assert_eq!(parse_owo_log_env("mux=debug", "speak"), None);
    }

    #[test]
    fn rfc3339_epoch_and_known_date() {
        assert_eq!(format_rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2026-12-10T17:00:00.123Z == 1796922000s + 123ms
        let ts = UNIX_EPOCH + Duration::from_secs(1_796_922_000) + Duration::from_millis(123);
        assert_eq!(format_rfc3339_utc(ts), "2026-12-10T17:00:00.123Z");
    }

    #[test]
    fn redacts_sensitive_keys_and_values() {
        let mut fields = Map::new();
        fields.insert("focused_pane".into(), Value::String("pane_1".into()));
        fields.insert("api_key".into(), Value::String("plain".into()));
        fields.insert("clipboard_text".into(), Value::String("copied".into()));
        fields.insert("transcript".into(), Value::String("hello world".into()));
        fields.insert("characters".into(), Value::String("a".into()));
        let fake_tok = ["ghp", "_12345678901234567890abcd"].concat();
        fields.insert("note".into(), Value::String(fake_tok));

        let redacted = redact_fields(fields);
        assert_eq!(
            redacted.get("focused_pane").and_then(Value::as_str),
            Some("pane_1")
        );
        for key in [
            "api_key",
            "clipboard_text",
            "transcript",
            "characters",
            "note",
        ] {
            assert_eq!(
                redacted.get(key).and_then(Value::as_str),
                Some(REDACTED),
                "expected {key} to be redacted"
            );
        }
    }

    #[test]
    fn writes_jsonl_respects_hot_reload_and_rotates() -> io::Result<()> {
        let dir = temp_test_dir("rotate")?;
        let log_dir = dir.join("logs");
        let logger = OwoLogger::new(LoggerConfig {
            service: "mux".into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir.clone()),
            max_file_bytes: 200,
            max_rotated_files: 2,
            env_override: None,
        })?;

        // Filtered out at Info level
        logger.log(LogLevel::Debug, "mux::input", "input.key_drop", Map::new())?;
        assert!(!logger.log_path().exists());

        // Hot-reload to Debug
        logger.set_level(LogLevel::Debug);
        for idx in 0..4 {
            let mut fields = Map::new();
            fields.insert("focused_pane".into(), Value::String(format!("pane_{idx}")));
            fields.insert("key_kind".into(), Value::String("printable".into()));
            fields.insert("ime_composing".into(), Value::Bool(false));
            fields.insert("handled".into(), Value::Bool(true));
            logger.emit(
                LogLevel::Debug,
                "mux::input::ime",
                "input.key_event",
                LogContext {
                    session_id: Some("sess_1"),
                    request_id: None,
                },
                fields,
            )?;
        }

        let dir_mode = fs::metadata(&log_dir)?.permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(logger.log_path())?.permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);

        let rotated_1 = rotated_path(&logger.log_path(), 1);
        assert!(rotated_1.exists(), "expected size-based rotation to create .1");
        let rotated_3 = rotated_path(&logger.log_path(), 3);
        assert!(!rotated_3.exists(), "must not exceed max_rotated_files");

        let content = fs::read_to_string(logger.log_path())?;
        for line in content.lines() {
            let parsed: Value = serde_json::from_str(line)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            assert_eq!(parsed["service"], "mux");
            assert_eq!(parsed["level"], "debug");
            assert_eq!(parsed["target"], "mux::input::ime");
            assert_eq!(parsed["event"], "input.key_event");
            assert_eq!(parsed["session_id"], "sess_1");
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_symlink_log_file_and_group_writable_dir() -> io::Result<()> {
        let dir = temp_test_dir("hardening")?;
        let victim = dir.join("victim.txt");
        fs::write(&victim, "untouched")?;

        let log_dir = dir.join("logs");
        fs::DirBuilder::new().mode(0o700).create(&log_dir)?;
        symlink(&victim, log_dir.join("mux.jsonl"))?;

        let logger = OwoLogger::new(LoggerConfig {
            service: "mux".into(),
            level: LogLevel::Info,
            log_dir: Some(log_dir.clone()),
            max_file_bytes: 1024,
            max_rotated_files: 2,
            env_override: None,
        })?;
        assert!(logger.log(LogLevel::Info, "mux", "test.symlink", Map::new()).is_err());
        assert_eq!(fs::read_to_string(&victim)?, "untouched");

        fs::remove_file(log_dir.join("mux.jsonl"))?;
        fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o770))?;
        assert!(logger.log(LogLevel::Info, "mux", "test.perms", Map::new()).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
