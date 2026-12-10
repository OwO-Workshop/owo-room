//! Zero-idle-CPU macOS `kqueue` (`EVFILT_VNODE`) configuration watcher running on
//! `QOS_CLASS_UTILITY` with atomic-rename re-arming and last-known-good rollback.

use std::ffi::CString;
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use owo_room_core::config::RoomConfig;
use owo_room_core::paths::{PathError, open_dir_nofollow};
use thiserror::Error;

const STOP_USER_IDENT: usize = 1;
const DEBOUNCE_NS: libc::c_long = 2_000_000; // 2 ms trailing debounce for atomic rename bursts
const MAX_DEBOUNCE_ITERS: usize = 25; // Cap trailing debounce at ~50 ms to prevent starvation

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

    /// OS `kqueue` / `kevent` / thread spawn error.
    #[error("kqueue watcher error ({op}): {source}")]
    Os {
        op: &'static str,
        #[source]
        source: io::Error,
    },
}

/// Event-driven macOS `kqueue` watcher for `~/.config/owo/room.toml`.
///
/// Runs on a dedicated `QOS_CLASS_UTILITY` thread (Apple Silicon Efficiency cores),
/// consumes 0% idle CPU via blocking `kevent`, re-arms vnode watches across atomic
/// `rename` / `delete` replacements, and retains the last-known-good [`RoomConfig`]
/// on any invalid edit.
pub struct ConfigWatcher {
    config: Arc<RwLock<RoomConfig>>,
    kq: Arc<OwnedFd>,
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

        // Verify parent directory has no symlink components before opening O_EVTONLY.
        let _ = open_dir_nofollow(parent)?;
        let dir_fd = open_evtonly_dir(parent)?;
        let initial_file_fd = open_evtonly_file(&config_path);

        // SAFETY: `kqueue()` takes no pointers and returns a new fd or -1.
        let raw_kq = unsafe { libc::kqueue() };
        if raw_kq < 0 {
            return Err(WatchError::Os {
                op: "kqueue",
                source: io::Error::last_os_error(),
            });
        }
        // SAFETY: `raw_kq` is newly created and owned here.
        let kq = Arc::new(unsafe { OwnedFd::from_raw_fd(raw_kq) });
        // Prevent child processes from inheriting the kqueue descriptor.
        // SAFETY: `kq` is a valid open file descriptor.
        if unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(WatchError::Os {
                op: "fcntl(FD_CLOEXEC)",
                source: io::Error::last_os_error(),
            });
        }

        // Register EVFILT_VNODE on parent dir + EVFILT_USER for instant clean shutdown.
        let mut reg = vec![
            vnode_kevent(
                dir_fd.as_raw_fd(),
                libc::NOTE_WRITE
                    | libc::NOTE_RENAME
                    | libc::NOTE_DELETE
                    | libc::NOTE_LINK
                    | libc::NOTE_EXTEND
                    | libc::NOTE_ATTRIB,
            ),
            libc::kevent {
                ident: STOP_USER_IDENT,
                filter: libc::EVFILT_USER,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            },
        ];
        if let Some(ref ffd) = initial_file_fd {
            reg.push(vnode_kevent(
                ffd.as_raw_fd(),
                libc::NOTE_WRITE
                    | libc::NOTE_RENAME
                    | libc::NOTE_DELETE
                    | libc::NOTE_EXTEND
                    | libc::NOTE_ATTRIB
                    | libc::NOTE_REVOKE,
            ));
        }
        register_kevents(kq.as_raw_fd(), &reg)?;

        let config = Arc::new(RwLock::new(initial));
        let stop = Arc::new(AtomicBool::new(false));

        let kq_thread = Arc::clone(&kq);
        let stop_thread = Arc::clone(&stop);
        let config_thread = Arc::clone(&config);

        let handle = thread::Builder::new()
            .name("owo-room-config-kqueue".to_string())
            .spawn(move || {
                // Schedule watcher on Apple Silicon Efficiency cores (QOS_CLASS_UTILITY).
                // SAFETY: `pthread_set_qos_class_self_np` operates only on the current thread.
                unsafe {
                    libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
                }

                watch_loop(
                    &kq_thread,
                    dir_fd,
                    initial_file_fd,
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
            kq,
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

    /// Signals the `kqueue` thread to exit via `EVFILT_USER` and waits for it to join.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        let trigger = libc::kevent {
            ident: STOP_USER_IDENT,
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

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn watch_loop<F>(
    kq: &OwnedFd,
    dir_fd: OwnedFd,
    mut file_fd: Option<OwnedFd>,
    config_path: &Path,
    config: &RwLock<RoomConfig>,
    stop: &AtomicBool,
    on_event: &F,
) where
    F: Fn(WatchEvent),
{
    let _keep_dir_open = dir_fd;
    let mut events = [zero_kevent(); 8];
    let mut last_fingerprint = file_fingerprint(config_path);
    let debounce_ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: DEBOUNCE_NS,
    };

    while !stop.load(Ordering::Acquire) {
        // Pure kernel event wait (0% idle CPU, zero polling).
        // SAFETY: `events` is a valid mutable stack array and `kq` is open.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                std::ptr::null(),
            )
        };
        if n == 0 {
            continue;
        }
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }

        let mut saw_stop = false;
        let mut need_rearm = file_fd.is_none();
        inspect_events(
            &events[..(n as usize)],
            file_fd.as_ref().map(AsRawFd::as_raw_fd),
            &mut saw_stop,
            &mut need_rearm,
        );
        if saw_stop || stop.load(Ordering::Acquire) {
            break;
        }

        // Coalesce rapid atomic rename/write bursts with a bounded 2 ms trailing debounce.
        for _ in 0..MAX_DEBOUNCE_ITERS {
            // SAFETY: `events` and `debounce_ts` are valid stack values.
            let more = unsafe {
                libc::kevent(
                    kq.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    &raw const debounce_ts,
                )
            };
            if more <= 0 {
                break;
            }
            inspect_events(
                &events[..(more as usize)],
                file_fd.as_ref().map(AsRawFd::as_raw_fd),
                &mut saw_stop,
                &mut need_rearm,
            );
            if saw_stop || stop.load(Ordering::Acquire) {
                break;
            }
        }
        if saw_stop || stop.load(Ordering::Acquire) {
            break;
        }

        // Re-arm file vnode watch after NOTE_RENAME / NOTE_DELETE / NOTE_REVOKE or initial creation.
        if need_rearm {
            // Dropping old `file_fd` automatically removes its kevent registration in the kernel.
            file_fd = open_evtonly_file(config_path);
            if let Some(ref new_ffd) = file_fd {
                let rearm = [vnode_kevent(
                    new_ffd.as_raw_fd(),
                    libc::NOTE_WRITE
                        | libc::NOTE_RENAME
                        | libc::NOTE_DELETE
                        | libc::NOTE_EXTEND
                        | libc::NOTE_ATTRIB
                        | libc::NOTE_REVOKE,
                )];
                if register_kevents(kq.as_raw_fd(), &rearm).is_err() {
                    file_fd = None;
                }
            }
        }

        // Skip unrelated directory events (e.g. sibling configs or pre-rename temp files).
        let current_fingerprint = file_fingerprint(config_path);
        if current_fingerprint == last_fingerprint {
            continue;
        }
        last_fingerprint = current_fingerprint;

        match RoomConfig::load_from_path(config_path) {
            Ok(new_cfg) => {
                let mut guard = match config.write() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if *guard != new_cfg {
                    *guard = new_cfg.clone();
                    drop(guard);
                    on_event(WatchEvent::Reloaded(new_cfg));
                }
            }
            Err(err) => {
                let err_msg = err.to_string();
                log_reload_error(config_path, &err_msg);
                on_event(WatchEvent::Rejected {
                    path: config_path.to_path_buf(),
                    error: err_msg,
                });
            }
        }
    }
}

fn inspect_events(
    events: &[libc::kevent],
    file_raw_fd: Option<libc::c_int>,
    saw_stop: &mut bool,
    need_rearm: &mut bool,
) {
    for ev in events {
        if ev.filter == libc::EVFILT_USER && ev.ident == STOP_USER_IDENT {
            *saw_stop = true;
        } else if ev.filter == libc::EVFILT_VNODE {
            if let Some(ffd) = file_raw_fd
                && ev.ident == ffd as usize
                && (ev.fflags & (libc::NOTE_RENAME | libc::NOTE_DELETE | libc::NOTE_REVOKE)) != 0
            {
                *need_rearm = true;
            }
            // Directory rename/write can also replace the target inode atomically.
            if file_raw_fd.is_none_or(|ffd| ev.ident != ffd as usize)
                && (ev.fflags & (libc::NOTE_WRITE | libc::NOTE_RENAME | libc::NOTE_LINK)) != 0
            {
                *need_rearm = true;
            }
        }
    }
}

fn vnode_kevent(fd: libc::c_int, fflags: u32) -> libc::kevent {
    libc::kevent {
        ident: fd as usize,
        filter: libc::EVFILT_VNODE,
        flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    }
}

fn register_kevents(kq_fd: libc::c_int, changes: &[libc::kevent]) -> Result<(), WatchError> {
    // SAFETY: `changes` is a valid slice of kevent structs and `kq_fd` is open.
    let rc = unsafe {
        libc::kevent(
            kq_fd,
            changes.as_ptr(),
            changes.len() as libc::c_int,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if rc < 0 {
        return Err(WatchError::Os {
            op: "kevent(register)",
            source: io::Error::last_os_error(),
        });
    }
    Ok(())
}

fn open_evtonly_dir(dir: &Path) -> Result<OwnedFd, WatchError> {
    let c_path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| {
        WatchError::Path(PathError::InvalidPath {
            path: dir.display().to_string(),
            reason: "directory path contains NUL byte",
        })
    })?;
    // SAFETY: `c_path` is a valid NUL-terminated C string; `O_CREAT` is not set.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_EVTONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(WatchError::Path(PathError::SymlinkRejected {
                path: dir.to_path_buf(),
            }));
        }
        return Err(WatchError::Os {
            op: "open(O_EVTONLY dir)",
            source: err,
        });
    }
    // SAFETY: `raw_fd` is a newly opened descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

fn open_evtonly_file(path: &Path) -> Option<OwnedFd> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a valid NUL-terminated C string; `O_CREAT` is not set.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_EVTONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return None;
    }
    // SAFETY: `raw_fd` is a newly opened descriptor.
    Some(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

fn log_reload_error(path: &Path, error: &str) {
    let escaped_path = escape_json_str(&path.display().to_string());
    let escaped_err = escape_json_str(error);
    let _ = writeln!(
        io::stderr(),
        "{{\"level\":\"error\",\"event\":\"config_reload_failed\",\"path\":\"{escaped_path}\",\"error\":\"{escaped_err}\"}}"
    );
}

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

const fn zero_kevent() -> libc::kevent {
    libc::kevent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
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
