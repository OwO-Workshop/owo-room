//! Full-duplex split `UnixStream`, non-blocking `kqueue` (macOS) / `poll(2)` (POSIX) readiness
//! helpers, and `EVFILT_VNODE` socket-directory watcher for zero-CPU reconnects.

use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::error::CtlError;
use crate::transport::set_nosigpipe;

/// Full-duplex split pair of handles referencing the same `AF_UNIX` stream.
pub struct SplitStream {
    pub reader: UnixStream,
    pub writer: UnixStream,
}

impl SplitStream {
    /// Clones `stream` into independent reader and writer halves with `SO_NOSIGPIPE`.
    pub fn split(stream: UnixStream) -> Result<Self, CtlError> {
        // Ignore EINVAL if the peer already closed the socket before split(); the socket
        // already has SO_NOSIGPIPE when created via connect_verified/accept_verified.
        if let Err(CtlError::Io { ref source, .. }) = set_nosigpipe(stream.as_raw_fd())
            && source.raw_os_error() != Some(libc::EINVAL)
        {
            return Err(CtlError::io(
                "setsockopt(SO_NOSIGPIPE)",
                std::io::Error::from_raw_os_error(source.raw_os_error().unwrap_or(0)),
            ));
        }
        let writer = stream
            .try_clone()
            .map_err(|err| CtlError::io("UnixStream::try_clone", err))?;
        Ok(Self {
            reader: stream,
            writer,
        })
    }
}

/// Readiness interest bitmask for [`wait_ready`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollInterest {
    Readable,
    Writable,
    ReadWrite,
}

/// Readiness result returned by [`wait_ready`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PollReady {
    pub readable: bool,
    pub writable: bool,
    pub hangup: bool,
}

/// Waits up to `timeout` for `fd` to become ready for `interest`.
///
/// Uses `kqueue` (`EVFILT_READ` / `EVFILT_WRITE`) on macOS and `poll(2)` on Linux/POSIX.
pub fn wait_ready(
    fd: RawFd,
    interest: PollInterest,
    timeout: Duration,
) -> Result<PollReady, CtlError> {
    #[cfg(target_os = "macos")]
    {
        macos::wait_ready_kqueue(fd, interest, timeout)
    }
    #[cfg(not(target_os = "macos"))]
    {
        posix::wait_ready_poll(fd, interest, timeout)
    }
}

/// Watches a socket parent directory for changes (`EVFILT_VNODE` on macOS, polling fallback on Linux)
/// so reconnecting clients wake up immediately when `owod.sock` appears without busy-looping.
pub struct DirWatcher {
    #[cfg(target_os = "macos")]
    inner: macos::KqueueDirWatcher,
    #[cfg(not(target_os = "macos"))]
    inner: posix::FallbackDirWatcher,
}

impl DirWatcher {
    /// Opens a watcher on `dir` (must be an existing non-symlink directory).
    pub fn new(dir: &Path) -> Result<Self, CtlError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                inner: macos::KqueueDirWatcher::new(dir)?,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(Self {
                inner: posix::FallbackDirWatcher::new(dir)?,
            })
        }
    }

    /// Waits up to `timeout` for a directory mutation event.
    ///
    /// Returns `Ok(true)` if the directory changed, or `Ok(false)` on timeout.
    pub fn wait_change(&mut self, timeout: Duration) -> Result<bool, CtlError> {
        self.inner.wait_change(timeout)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::Duration;

    use super::{PollInterest, PollReady};
    use crate::error::CtlError;

    fn to_timespec(timeout: Duration) -> libc::timespec {
        libc::timespec {
            tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(timeout.subsec_nanos()),
        }
    }

    pub(super) fn wait_ready_kqueue(
        fd: RawFd,
        interest: PollInterest,
        timeout: Duration,
    ) -> Result<PollReady, CtlError> {
        // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1.
        let kq_raw = unsafe { libc::kqueue() };
        if kq_raw < 0 {
            return Err(CtlError::io("kqueue", std::io::Error::last_os_error()));
        }
        // SAFETY: `kq_raw` is a newly created valid kqueue descriptor.
        let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };

        let mut changes = [libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        }; 2];
        let mut nchanges = 0;

        if matches!(interest, PollInterest::Readable | PollInterest::ReadWrite) {
            changes[nchanges] = libc::kevent {
                ident: fd as usize,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            nchanges += 1;
        }
        if matches!(interest, PollInterest::Writable | PollInterest::ReadWrite) {
            changes[nchanges] = libc::kevent {
                ident: fd as usize,
                filter: libc::EVFILT_WRITE,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            nchanges += 1;
        }

        let mut events = [libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        }; 2];
        let ts = to_timespec(timeout);

        // SAFETY: `changes`, `events`, and `ts` are valid stack pointers matching counts.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                changes.as_ptr(),
                nchanges as libc::c_int,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                &ts,
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(PollReady::default());
            }
            return Err(CtlError::io("kevent", err));
        }

        let mut ready = PollReady::default();
        for ev in &events[..n as usize] {
            if (ev.flags & libc::EV_ERROR) != 0 {
                if ev.data != 0 {
                    let errno = i32::try_from(ev.data).unwrap_or(libc::EINVAL);
                    return Err(CtlError::io(
                        "kevent(EV_ERROR)",
                        std::io::Error::from_raw_os_error(errno),
                    ));
                }
                continue;
            }
            if ev.filter == libc::EVFILT_READ {
                ready.readable = true;
            }
            if ev.filter == libc::EVFILT_WRITE {
                ready.writable = true;
            }
            if (ev.flags & libc::EV_EOF) != 0 {
                ready.hangup = true;
            }
        }
        Ok(ready)
    }

    pub(super) struct KqueueDirWatcher {
        kq: OwnedFd,
        _dir_fd: OwnedFd,
    }

    impl KqueueDirWatcher {
        pub(super) fn new(dir: &Path) -> Result<Self, CtlError> {
            let c_path =
                CString::new(dir.as_os_str().as_bytes()).map_err(|_| CtlError::InvalidPath {
                    path: dir.display().to_string(),
                    reason: "directory path contains NUL byte".into(),
                })?;

            // SAFETY: `O_EVTONLY | O_NOFOLLOW | O_DIRECTORY` opens a non-symlink dir for kqueue only.
            let dir_raw = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_EVTONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if dir_raw < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ELOOP) {
                    return Err(CtlError::SymlinkRefused(dir.to_path_buf()));
                }
                return Err(CtlError::io(
                    format!("open dir for EVFILT_VNODE {}", dir.display()),
                    err,
                ));
            }
            // SAFETY: `dir_raw` is a valid newly opened descriptor.
            let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_raw) };

            // SAFETY: `kqueue()` returns a new fd or -1.
            let kq_raw = unsafe { libc::kqueue() };
            if kq_raw < 0 {
                return Err(CtlError::io("kqueue", std::io::Error::last_os_error()));
            }
            // SAFETY: `kq_raw` is a valid newly opened descriptor.
            let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };

            let change = libc::kevent {
                ident: dir_fd.as_raw_fd() as usize,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE
                    | libc::NOTE_RENAME
                    | libc::NOTE_DELETE
                    | libc::NOTE_ATTRIB,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: registers the vnode filter on `kq`.
            let rc = unsafe {
                libc::kevent(
                    kq.as_raw_fd(),
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if rc < 0 {
                return Err(CtlError::io(
                    "kevent(EVFILT_VNODE)",
                    std::io::Error::last_os_error(),
                ));
            }

            Ok(Self {
                kq,
                _dir_fd: dir_fd,
            })
        }

        pub(super) fn wait_change(&mut self, timeout: Duration) -> Result<bool, CtlError> {
            let mut ev = libc::kevent {
                ident: 0,
                filter: 0,
                flags: 0,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            let ts = to_timespec(timeout);
            // SAFETY: `ev` and `ts` are valid stack pointers.
            let n = unsafe {
                libc::kevent(
                    self.kq.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut ev,
                    1,
                    &ts,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    return Ok(false);
                }
                return Err(CtlError::io("kevent wait_change", err));
            }
            Ok(n > 0)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod posix {
    use std::fs;
    use std::os::fd::RawFd;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime};

    use super::{PollInterest, PollReady};
    use crate::error::CtlError;

    pub(super) fn wait_ready_poll(
        fd: RawFd,
        interest: PollInterest,
        timeout: Duration,
    ) -> Result<PollReady, CtlError> {
        let mut events: libc::c_short = 0;
        if matches!(interest, PollInterest::Readable | PollInterest::ReadWrite) {
            events |= libc::POLLIN;
        }
        if matches!(interest, PollInterest::Writable | PollInterest::ReadWrite) {
            events |= libc::POLLOUT;
        }
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let timeout_ms = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `pfd` points to 1 valid `pollfd` struct.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(PollReady::default());
            }
            return Err(CtlError::io("poll", err));
        }
        if rc == 0 {
            return Ok(PollReady::default());
        }
        Ok(PollReady {
            readable: (pfd.revents & libc::POLLIN) != 0,
            writable: (pfd.revents & libc::POLLOUT) != 0,
            hangup: (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0,
        })
    }

    pub(super) struct FallbackDirWatcher {
        dir: PathBuf,
        last_modified: Option<SystemTime>,
    }

    impl FallbackDirWatcher {
        pub(super) fn new(dir: &Path) -> Result<Self, CtlError> {
            let meta = fs::symlink_metadata(dir)
                .map_err(|err| CtlError::io(format!("lstat {}", dir.display()), err))?;
            if meta.file_type().is_symlink() {
                return Err(CtlError::SymlinkRefused(dir.to_path_buf()));
            }
            Ok(Self {
                dir: dir.to_path_buf(),
                last_modified: meta.modified().ok(),
            })
        }

        pub(super) fn wait_change(&mut self, timeout: Duration) -> Result<bool, CtlError> {
            let deadline = Instant::now().checked_add(timeout);
            let step = Duration::from_millis(25);
            loop {
                if let Ok(meta) = fs::symlink_metadata(&self.dir) {
                    let cur = meta.modified().ok();
                    if cur != self.last_modified {
                        self.last_modified = cur;
                        return Ok(true);
                    }
                }
                let sleep_for = match deadline {
                    Some(dl) => {
                        let now = Instant::now();
                        if now >= dl {
                            return Ok(false);
                        }
                        dl.saturating_duration_since(now).min(step)
                    }
                    None => step,
                };
                std::thread::sleep(sleep_for);
            }
        }
    }
}
