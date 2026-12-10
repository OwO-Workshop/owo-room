//! Append-only, tamper-resistant JSONL audit log for Phase 3 terminal co-working (`[ROOM-12]`).
//!
//! Enforces:
//! - Default path: `~/Library/Application Support/owo/room/pty-audit.jsonl` (via `RoomPaths`).
//! - Parent directory created with `0700` permissions (rejecting symlinks).
//! - Target file opened with `O_WRONLY | O_CREAT | O_APPEND | O_NOFOLLOW | O_CLOEXEC` and
//!   mode `0600`, then verified via `fstat` (regular file, current UID, exact `0600` mode).
//! - Structured RFC 3339 UTC timestamps.
//! - Zero raw secrets, capability tokens, approval tokens, or raw stdin bytes ever logged.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use owo_room_core::paths::{PathError, RoomPaths, ensure_dir_0700};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::pty_grants::PtyMode;

/// Canonical filename for the Phase 3 PTY audit log inside `~/Library/Application Support/owo/room/`.
pub const PTY_AUDIT_FILENAME: &str = "pty-audit.jsonl";

/// Typed fail-closed errors for [`PtyAuditLogger`].
#[derive(Debug, Error)]
pub enum PtyAuditError {
    /// Hardened parent directory or path resolution failed.
    #[error(transparent)]
    Path(#[from] PathError),

    /// Target audit path is a symlink (`O_NOFOLLOW` -> `ELOOP`).
    #[error("refusing to open symlinked PTY audit log: {}", path.display())]
    SymlinkRejected { path: PathBuf },

    /// Target audit path is not a regular file (e.g., FIFO, directory, socket, device).
    #[error("PTY audit log path is not a regular file: {}", path.display())]
    NotRegularFile { path: PathBuf },

    /// Target audit path is not owned by the current effective UID.
    #[error("PTY audit log owner UID {found} does not match current UID {expected}")]
    OwnerMismatch { expected: u32, found: u32 },

    /// Target audit path has looser permissions than `0600`.
    #[error(
        "PTY audit log has insecure permissions {mode:#05o} (required 0600): {}",
        path.display()
    )]
    InsecurePermissions { path: PathBuf, mode: u32 },

    /// Audit path contains an interior NUL byte or has no parent directory.
    #[error("invalid PTY audit log path: {}", path.display())]
    InvalidPath { path: PathBuf },

    /// JSON serialization failed.
    #[error("failed to serialize PTY audit event: {0}")]
    Serialize(#[from] serde_json::Error),

    /// Underlying OS I/O error.
    #[error("PTY audit log I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Internal mutex was poisoned.
    #[error("PTY audit logger lock poisoned")]
    LockPoisoned,
}

/// Structured lifecycle and security events persisted to `pty-audit.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PtyAuditEvent {
    GrantIssued {
        peer_id: String,
        mux_session_id: u64,
        mode: PtyMode,
        expires_at_unix_ms: u64,
    },
    GrantRevoked {
        peer_id: String,
        mux_session_id: u64,
        reason: String,
    },
    GrantExpired {
        peer_id: String,
        mux_session_id: u64,
    },
    PtyConnected {
        peer_id: String,
        mux_session_id: u64,
        mode: PtyMode,
    },
    PtyDisconnected {
        peer_id: String,
        mux_session_id: u64,
        reason: String,
    },
    WatchStdinViolation {
        peer_id: String,
        mux_session_id: u64,
        violation_count: u32,
        dropped_bytes: usize,
    },
    DriveStdinBytes {
        peer_id: String,
        mux_session_id: u64,
        byte_count: usize,
    },
    KillSwitchTriggered {
        revoked_grant_count: usize,
        severed_stream_count: usize,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize)]
struct AuditEnvelope<'a> {
    timestamp: String,
    #[serde(flatten)]
    event: &'a PtyAuditEvent,
}

/// Append-only, `0600` + `O_NOFOLLOW` hardened JSONL audit logger.
pub struct PtyAuditLogger {
    path: PathBuf,
    file: Mutex<File>,
}

impl PtyAuditLogger {
    /// Opens or creates the default audit log at
    /// `~/Library/Application Support/owo/room/pty-audit.jsonl`.
    pub fn open_default() -> Result<Self, PtyAuditError> {
        let paths = RoomPaths::from_env()?;
        Self::open_at(paths.runtime_dir().join(PTY_AUDIT_FILENAME))
    }

    /// Opens or creates a hardened `0600` `O_NOFOLLOW` JSONL audit log at `path`.
    pub fn open_at(path: impl Into<PathBuf>) -> Result<Self, PtyAuditError> {
        let path = path.into();
        let parent = path
            .parent()
            .ok_or_else(|| PtyAuditError::InvalidPath { path: path.clone() })?;
        ensure_dir_0700(parent)?;

        let file = open_append_0600_nofollow(&path)?;
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Returns the filesystem path backing this audit logger.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one structured JSONL audit record with an RFC 3339 UTC timestamp.
    pub fn record(&self, event: &PtyAuditEvent) -> Result<(), PtyAuditError> {
        let envelope = AuditEnvelope {
            timestamp: format_rfc3339_utc(SystemTime::now()),
            event,
        };
        let mut line = serde_json::to_string(&envelope)?;
        line.push('\n');

        let mut guard = self.file.lock().map_err(|_| PtyAuditError::LockPoisoned)?;
        guard
            .write_all(line.as_bytes())
            .and_then(|()| guard.flush())
            .map_err(|source| PtyAuditError::Io {
                path: self.path.clone(),
                source,
            })
    }
}

fn open_append_0600_nofollow(path: &Path) -> Result<File, PtyAuditError> {
    let c_path =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| PtyAuditError::InvalidPath {
            path: path.to_path_buf(),
        })?;

    let flags = libc::O_WRONLY
        | libc::O_CREAT
        | libc::O_APPEND
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC;
    // SAFETY: `c_path` is a valid NUL-terminated C string and `mode` is passed as `c_uint`
    // for `O_CREAT` on Darwin/POSIX. `O_NONBLOCK` prevents blocking on a pre-planted FIFO.
    let raw_fd = unsafe { libc::open(c_path.as_ptr(), flags, 0o600 as libc::c_uint) };
    if raw_fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(PtyAuditError::SymlinkRejected {
                path: path.to_path_buf(),
            });
        }
        if err.raw_os_error() == Some(libc::ENXIO) {
            return Err(PtyAuditError::NotRegularFile {
                path: path.to_path_buf(),
            });
        }
        return Err(PtyAuditError::Io {
            path: path.to_path_buf(),
            source: err,
        });
    }

    // SAFETY: `raw_fd` was just returned by `libc::open` and is owned exclusively here.
    let file = unsafe { File::from_raw_fd(raw_fd) };

    // SAFETY: `libc::stat` is a plain C struct of integer/timespec scalars; all-zero bytes
    // is a valid bit pattern before `fstat` overwrites it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `file.as_raw_fd()` is an open descriptor and `st` is a valid mutable `libc::stat`.
    let rc = unsafe { libc::fstat(file.as_raw_fd(), &mut st) };
    if rc != 0 {
        return Err(PtyAuditError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }

    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(PtyAuditError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }

    // Clear O_NONBLOCK now that we have verified `file` is a regular file.
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
    let cur_flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if cur_flags >= 0 {
        // SAFETY: clearing `O_NONBLOCK` on an owned valid regular-file descriptor.
        let _ = unsafe {
            libc::fcntl(
                file.as_raw_fd(),
                libc::F_SETFL,
                cur_flags & !libc::O_NONBLOCK,
            )
        };
    }

    // SAFETY: `geteuid` has no preconditions and always succeeds.
    let expected_uid = unsafe { libc::geteuid() };
    if st.st_uid != expected_uid {
        return Err(PtyAuditError::OwnerMismatch {
            expected: expected_uid,
            found: st.st_uid,
        });
    }

    let mode = u32::from(st.st_mode) & 0o777;
    if mode != 0o600 {
        return Err(PtyAuditError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
        });
    }

    Ok(file)
}

/// Formats `time` as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.sssZ`) without external crates.
#[must_use]
pub fn format_rfc3339_utc(time: SystemTime) -> String {
    let dur = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO);
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();

    let days_since_epoch = i64::try_from(total_secs / 86_400).unwrap_or(0);
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let (year, month, day) = civil_from_days(days_since_epoch);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm converting Unix epoch days to `(year, month, day)`.
const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn unique_test_dir(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let base = std::env::temp_dir().join(format!(
            "owo-room-audit-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        if base.exists() {
            fs::remove_dir_all(&base)?;
        }
        fs::create_dir_all(&base)?;
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700))?;
        Ok(base)
    }

    #[test]
    fn creates_0600_audit_log_and_writes_valid_jsonl_without_secrets()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_test_dir("create")?;
        let log_path = dir.join("room").join(PTY_AUDIT_FILENAME);

        let logger = PtyAuditLogger::open_at(&log_path)?;
        let meta = fs::metadata(&log_path)?;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        logger.record(&PtyAuditEvent::GrantIssued {
            peer_id: "peer-1".to_owned(),
            mux_session_id: 42,
            mode: PtyMode::Watch,
            expires_at_unix_ms: 1_700_000_000_000,
        })?;
        logger.record(&PtyAuditEvent::WatchStdinViolation {
            peer_id: "peer-1".to_owned(),
            mux_session_id: 42,
            violation_count: 1,
            dropped_bytes: 5,
        })?;
        logger.record(&PtyAuditEvent::DriveStdinBytes {
            peer_id: "peer-1".to_owned(),
            mux_session_id: 42,
            byte_count: 12,
        })?;
        logger.record(&PtyAuditEvent::KillSwitchTriggered {
            revoked_grant_count: 2,
            severed_stream_count: 3,
            elapsed_ms: 4,
        })?;

        let raw = fs::read_to_string(&log_path)?;
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 4);
        for line in &lines {
            let parsed: serde_json::Value = serde_json::from_str(line)?;
            let ts = parsed
                .get("timestamp")
                .and_then(serde_json::Value::as_str)
                .ok_or("missing RFC 3339 timestamp")?;
            assert!(ts.ends_with('Z'));
            assert!(ts.contains('T'));
            assert!(parsed.get("approval_token").is_none());
            assert!(parsed.get("secret").is_none());
            assert!(parsed.get("data").is_none());
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_preplanted_symlink_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_test_dir("symlink")?;
        let target = dir.join("real.txt");
        fs::write(&target, b"decoy")?;
        let link = dir.join(PTY_AUDIT_FILENAME);
        symlink(&target, &link)?;

        let err = PtyAuditLogger::open_at(&link);
        assert!(matches!(err, Err(PtyAuditError::SymlinkRejected { .. })));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_loose_file_permissions_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_test_dir("perms")?;
        let log_path = dir.join(PTY_AUDIT_FILENAME);
        fs::write(&log_path, b"")?;
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o644))?;

        let err = PtyAuditLogger::open_at(&log_path);
        assert!(matches!(
            err,
            Err(PtyAuditError::InsecurePermissions { mode: 0o644, .. })
        ));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_preplanted_fifo_without_blocking() -> Result<(), Box<dyn std::error::Error>> {
        let dir = unique_test_dir("fifo")?;
        let fifo_path = dir.join(PTY_AUDIT_FILENAME);
        let c_path = CString::new(fifo_path.as_os_str().as_bytes())?;
        // SAFETY: `c_path` is a valid NUL-terminated C string for creating a test FIFO.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", io::Error::last_os_error());

        let err = PtyAuditLogger::open_at(&fifo_path);
        assert!(matches!(err, Err(PtyAuditError::NotRegularFile { .. })));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rfc3339_epoch_and_known_date_format() {
        assert_eq!(format_rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let y2026 = UNIX_EPOCH + std::time::Duration::from_secs(1_767_225_600);
        assert_eq!(format_rfc3339_utc(y2026), "2026-01-01T00:00:00.000Z");
    }
}
