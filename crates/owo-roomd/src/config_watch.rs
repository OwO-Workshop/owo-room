//! Event-driven configuration watcher backed by `owo_ctl::io_poll::DirWatcher`
//! running on `QOS_CLASS_UTILITY` with atomic-rename detection and last-known-good rollback.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use owo_ctl::error::CtlError;
use owo_ctl::io_poll::DirWatcher;
use owo_ctl::{LogContext, LogLevel};
use owo_room_core::config::RoomConfig;
use owo_room_core::paths::{PathError, open_dir_nofollow};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::daemon::set_current_thread_utility_qos;
use crate::logging::emit_room_log;

const WATCH_WAIT_TIMEOUT: Duration = Duration::from_millis(50);
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(2);
const MAX_DEBOUNCE_ITERS: usize = 10;

/// Events emitted by [`ConfigWatcher`] whenever a reload attempt completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// A valid configuration was loaded and promoted to active.
    Reloaded(RoomConfig),
    /// A reload failed validation or I/O; last-known-good config was preserved.
    Rejected { path: PathBuf, error: String },
}

/// Errors returned when starting [`ConfigWatcher`].
#[derive(Debug, Error)]
pub enum WatchError {
    /// Config path has no valid parent directory or failed symlink hardening.
    #[error(transparent)]
    Path(#[from] PathError),

    /// OS watcher or thread spawn error.
    #[error("config watcher error ({op}): {source}")]
    Os {
        op: &'static str,
        #[source]
        source: io::Error,
    },
}

/// Event-driven configuration watcher for `~/.config/owo/room.toml`.
///
/// Uses `owo_ctl::io_poll::DirWatcher` on a dedicated `QOS_CLASS_UTILITY` thread
/// (Apple Silicon Efficiency cores), wakes immediately on atomic `rename` replacements,
/// and retains the last-known-good [`RoomConfig`] on any invalid edit.
pub struct ConfigWatcher {
    config: Arc<RwLock<RoomConfig>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `config_path` with `initial` as the initial last-known-good config.
    pub fn start(config_path: PathBuf, initial: RoomConfig) -> Result<Self, WatchError> {
        Self::start_with_observer(config_path, initial, |_| {})
    }

    /// Starts watching `config_path`, invoking `on_event` after each reload or rejection.
    pub fn start_with_observer<F>(
        config_path: PathBuf,
        initial: RoomConfig,
        on_event: F,
    ) -> Result<Self, WatchError>
    where
        F: Fn(WatchEvent) + Send + 'static,
    {
        let parent = config_path.parent().ok_or_else(|| {
            WatchError::Path(PathError::InvalidPath {
                path: config_path.display().to_string(),
                reason: "config path has no parent directory",
            })
        })?;

        // Verify parent directory has no symlink components before arming DirWatcher.
        let _ = open_dir_nofollow(parent)?;
        let dir_watcher = DirWatcher::new(parent).map_err(map_ctl_watch_err)?;

        let config = Arc::new(RwLock::new(initial));
        let stop = Arc::new(AtomicBool::new(false));

        let stop_thread = Arc::clone(&stop);
        let config_thread = Arc::clone(&config);

        let handle = thread::Builder::new()
            .name("owo-room-config-watch".to_string())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                watch_loop(
                    dir_watcher,
                    &config_path,
                    &config_thread,
                    &stop_thread,
                    &on_event,
                );
            })
            .map_err(|source| WatchError::Os {
                op: "thread::spawn",
                source,
            })?;

        Ok(Self {
            config,
            stop,
            handle: Some(handle),
        })
    }

    /// Returns a snapshot of the current last-known-good configuration.
    #[must_use]
    pub fn current_config(&self) -> RoomConfig {
        match self.config.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Signals the watcher thread to exit and waits for it to join.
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

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn map_ctl_watch_err(err: CtlError) -> WatchError {
    match err {
        CtlError::SymlinkRefused(path) => WatchError::Path(PathError::SymlinkRejected { path }),
        CtlError::InvalidPath { path, .. } => WatchError::Path(PathError::InvalidPath {
            path,
            reason: "invalid directory path",
        }),
        CtlError::Io { source, .. } => WatchError::Os {
            op: "DirWatcher::new",
            source,
        },
        other => WatchError::Os {
            op: "DirWatcher::new",
            source: io::Error::other(other.to_string()),
        },
    }
}

fn watch_loop<F>(
    mut dir_watcher: DirWatcher,
    config_path: &Path,
    config: &RwLock<RoomConfig>,
    stop: &AtomicBool,
    on_event: &F,
) where
    F: Fn(WatchEvent),
{
    let mut last_fingerprint = file_fingerprint(config_path);

    while wait_for_file_change(&mut dir_watcher, config_path, &mut last_fingerprint, stop) {
        match RoomConfig::load_from_path(config_path) {
            Ok(new_cfg) => {
                let mut guard = match config.write() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if *guard != new_cfg {
                    *guard = new_cfg.clone();
                    drop(guard);
                    let mut fields = Map::new();
                    fields.insert(
                        "max_peers".to_owned(),
                        Value::Number(serde_json::Number::from(new_cfg.session.max_peers)),
                    );
                    emit_room_log(
                        LogLevel::Info,
                        "room::config_watch",
                        "config.reloaded",
                        LogContext::default(),
                        fields,
                    );
                    on_event(WatchEvent::Reloaded(new_cfg));
                }
            }
            Err(err) => {
                let err_msg = err.to_string();
                log_reload_error(&err_msg);
                on_event(WatchEvent::Rejected {
                    path: config_path.to_path_buf(),
                    error: err_msg,
                });
            }
        }
    }
}

/// Waits for `target_path`'s [`FileFingerprint`] to change using `dir_watcher` with a
/// bounded 2 ms trailing debounce. Returns `true` when a change occurred or `false` on `stop`.
pub(crate) fn wait_for_file_change(
    dir_watcher: &mut DirWatcher,
    target_path: &Path,
    last_fingerprint: &mut Option<FileFingerprint>,
    stop: &AtomicBool,
) -> bool {
    while !stop.load(Ordering::Acquire) {
        match dir_watcher.wait_change(WATCH_WAIT_TIMEOUT) {
            Ok(true) => {
                // Coalesce rapid atomic rename/write bursts with a bounded 2 ms trailing debounce.
                for _ in 0..MAX_DEBOUNCE_ITERS {
                    if stop.load(Ordering::Acquire) {
                        return false;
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
                    return false;
                }
                thread::sleep(WATCH_WAIT_TIMEOUT);
            }
        }

        if stop.load(Ordering::Acquire) {
            return false;
        }

        // Skip unrelated directory events while still detecting in-place writes on timeout wakes.
        let current_fingerprint = file_fingerprint(target_path);
        if current_fingerprint != *last_fingerprint {
            *last_fingerprint = current_fingerprint;
            return true;
        }
    }
    false
}

fn log_reload_error(error: &str) {
    let mut fields = Map::new();
    fields.insert("error".to_owned(), Value::String(error.to_owned()));
    emit_room_log(
        LogLevel::Error,
        "room::config_watch",
        "config.reload_failed",
        LogContext::default(),
        fields,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    is_symlink: bool,
}

pub(crate) fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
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
    use owo_room_core::config::write_atomic_0600;
    use std::fs;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    static WATCH_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self, io::Error> {
            let seq = WATCH_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "owo-room-watch-test-{label}-{}-{seq}",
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
    fn reloads_valid_atomic_updates_and_preserves_lkg_on_invalid_edits()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("reload")?;
        let cfg_path = dir.path().join("room.toml");

        let initial = RoomConfig::default();
        write_atomic_0600(&cfg_path, &initial)?;

        let (tx, rx) = mpsc::channel::<WatchEvent>();
        let watcher =
            ConfigWatcher::start_with_observer(cfg_path.clone(), initial.clone(), move |ev| {
                let _ = tx.send(ev);
            })?;

        // 1. Valid atomic update via write_atomic_0600 (save-via-rename).
        let mut updated = initial.clone();
        updated.session.max_peers = 9;
        write_atomic_0600(&cfg_path, &updated)?;

        let ev = rx.recv_timeout(Duration::from_secs(3))?;
        assert_eq!(ev, WatchEvent::Reloaded(updated.clone()));
        assert_eq!(watcher.current_config(), updated);

        // 2. Invalid TOML -> must reject and retain last-known-good (`max_peers == 9`).
        fs::write(&cfg_path, "schema_version = 1\n[broken\n")?;
        let ev = rx.recv_timeout(Duration::from_secs(3))?;
        assert!(matches!(ev, WatchEvent::Rejected { .. }));
        assert_eq!(watcher.current_config(), updated);

        // 3. Unknown field -> must reject and retain last-known-good.
        fs::write(&cfg_path, "schema_version = 1\nrogue_key = true\n")?;
        let ev = rx.recv_timeout(Duration::from_secs(3))?;
        assert!(matches!(ev, WatchEvent::Rejected { .. }));
        assert_eq!(watcher.current_config(), updated);

        // 4. Oversized (> 64 KiB) file -> must reject and retain last-known-good.
        let mut big = String::from("schema_version = 1\n# ");
        big.push_str(&"x".repeat(65 * 1024));
        fs::write(&cfg_path, big)?;
        let ev = rx.recv_timeout(Duration::from_secs(3))?;
        assert!(matches!(ev, WatchEvent::Rejected { .. }));
        assert_eq!(watcher.current_config(), updated);

        // 5. Subsequent valid atomic rename still works (proves vnode watch re-armed).
        let mut recovered = updated.clone();
        recovered.session.max_peers = 12;
        write_atomic_0600(&cfg_path, &recovered)?;
        let ev = rx.recv_timeout(Duration::from_secs(3))?;
        assert_eq!(ev, WatchEvent::Reloaded(recovered.clone()));
        assert_eq!(watcher.current_config(), recovered);

        // 6. Clean instant shutdown without busy-looping.
        let stop_start = Instant::now();
        watcher.stop();
        assert!(
            stop_start.elapsed() < Duration::from_secs(1),
            "EVFILT_USER shutdown should be immediate"
        );
        Ok(())
    }
}
