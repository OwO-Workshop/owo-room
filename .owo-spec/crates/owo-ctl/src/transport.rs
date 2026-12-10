//! Hardened `std` `AF_UNIX` transport (`0700` dir / `0600` socket, `SUN_LEN <= 103`,
//! `_CS_DARWIN_USER_TEMP_DIR` fallback, `flock` lockfile, `umask(0o077)`, `SO_NOSIGPIPE`).

use std::ffi::CString;
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::MAX_SUN_PATH_BYTES;
use crate::error::CtlError;
use crate::peer::{PeerAuthPolicy, VerifiedPeer, verify_peer_with_policy};

/// Canonical `owod` socket filename.
pub const DEFAULT_SOCKET_NAME: &str = "owod.sock";

/// Canonical `owod` exclusive bind lock filename.
pub const DEFAULT_LOCK_NAME: &str = ".owod.lock";

static UMASK_LOCK: Mutex<()> = Mutex::new(());

fn current_euid() -> u32 {
    // SAFETY: `geteuid()` is thread-safe and infallible.
    unsafe { libc::geteuid() }
}

/// Validates a Unix socket path against empty input, `SUN_LEN > 103`, NUL/control bytes,
/// and `..` path traversal components.
pub fn validate_socket_path(path: &Path) -> Result<(), CtlError> {
    let raw = path.as_os_str().as_bytes();
    if raw.is_empty() {
        return Err(CtlError::InvalidPath {
            path: String::new(),
            reason: "socket path is empty".into(),
        });
    }
    if raw.len() > MAX_SUN_PATH_BYTES {
        return Err(CtlError::InvalidPath {
            path: path.display().to_string(),
            reason: format!(
                "socket path is {} bytes, exceeding {MAX_SUN_PATH_BYTES}-byte sun_path limit",
                raw.len()
            ),
        });
    }
    if raw.iter().any(|&b| b == 0 || b < 0x20) {
        return Err(CtlError::InvalidPath {
            path: path.display().to_string(),
            reason: "socket path contains NUL or control bytes".into(),
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CtlError::InvalidPath {
                path: path.display().to_string(),
                reason: "socket path contains disallowed '..' traversal".into(),
            });
        }
    }
    Ok(())
}

/// Deterministic `owod.sock` path resolution per `SPEC.md` §2.1:
/// 1. `$OWO_CTL_SOCK` (validated, must be `<= 103` B).
/// 2. `$OWO_RUNTIME_DIR/owod.sock` (default `~/Library/Application Support/owo/owod.sock`) if `<= 103` B.
/// 3. `<confstr(_CS_DARWIN_USER_TEMP_DIR)>/owo/owod.sock` fallback on macOS.
pub fn resolve_socket_path() -> Result<PathBuf, CtlError> {
    let env_sock = std::env::var_os("OWO_CTL_SOCK").map(PathBuf::from);
    let env_runtime = std::env::var_os("OWO_RUNTIME_DIR").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let darwin_tmp = darwin_user_temp_dir();
    resolve_socket_path_with(
        env_sock.as_deref(),
        env_runtime.as_deref(),
        home.as_deref(),
        darwin_tmp.as_deref(),
    )
}

/// Pure, testable socket path resolver backing [`resolve_socket_path`].
pub fn resolve_socket_path_with(
    env_ctl_sock: Option<&Path>,
    env_runtime_dir: Option<&Path>,
    home_dir: Option<&Path>,
    darwin_user_temp_dir: Option<&Path>,
) -> Result<PathBuf, CtlError> {
    if let Some(explicit) = env_ctl_sock
        && !explicit.as_os_str().is_empty()
    {
        validate_socket_path(explicit)?;
        return Ok(explicit.to_path_buf());
    }

    let primary = if let Some(rt) = env_runtime_dir
        && !rt.as_os_str().is_empty()
    {
        Some(rt.join(DEFAULT_SOCKET_NAME))
    } else {
        home_dir.map(|h| {
            h.join("Library")
                .join("Application Support")
                .join("owo")
                .join(DEFAULT_SOCKET_NAME)
        })
    };

    if let Some(ref candidate) = primary
        && candidate.as_os_str().as_bytes().len() <= MAX_SUN_PATH_BYTES
    {
        validate_socket_path(candidate)?;
        return Ok(candidate.clone());
    }

    if let Some(tmp_dir) = darwin_user_temp_dir
        && !tmp_dir.as_os_str().is_empty()
    {
        let fallback = tmp_dir.join("owo").join(DEFAULT_SOCKET_NAME);
        validate_socket_path(&fallback)?;
        return Ok(fallback);
    }

    Err(CtlError::InvalidPath {
        path: primary
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        reason: format!(
            "cannot resolve socket path within {MAX_SUN_PATH_BYTES} bytes (no valid _CS_DARWIN_USER_TEMP_DIR fallback)"
        ),
    })
}

/// Queries macOS `confstr(_CS_DARWIN_USER_TEMP_DIR)` without trusting `$TMPDIR` or `/tmp`.
#[cfg(target_os = "macos")]
#[must_use]
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    const CS_DARWIN_USER_TEMP_DIR: libc::c_int = 65537;
    // SAFETY: `confstr(name, null, 0)` queries the required buffer size.
    let needed = unsafe { libc::confstr(CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 4096 {
        return None;
    }
    let mut buf = vec![0u8; needed];
    // SAFETY: `buf` has length `needed` writable bytes.
    let written = unsafe {
        libc::confstr(
            CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    if written == 0 || written > buf.len() {
        return None;
    }
    let slice = &buf[..written.saturating_sub(1)];
    if slice.is_empty() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(slice)))
}

#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    None
}

/// Ensures `dir` exists as a non-symlink directory owned by `geteuid()` with mode `0700`.
///
/// Legacy `0755` user-owned directories are auto-tightened to `0700` via `O_DIRECTORY | O_NOFOLLOW`
/// + `fchmod` (Pillar 6 self-healing).
pub fn ensure_socket_dir(dir: &Path) -> Result<(), CtlError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(CtlError::SymlinkRefused(dir.to_path_buf()));
        }
        Ok(_) => {}
        Err(ref err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _guard = UMASK_LOCK.lock().map_err(|_| CtlError::LockPoisoned)?;
            // SAFETY: `umask()` is serialized by `UMASK_LOCK` and restored immediately.
            let prev = unsafe { libc::umask(0o077) };
            let created = fs::create_dir_all(dir);
            // SAFETY: restores the prior process umask under `UMASK_LOCK`.
            unsafe { libc::umask(prev) };
            created.map_err(|e| CtlError::io(format!("create_dir_all {}", dir.display()), e))?;
        }
        Err(err) => {
            return Err(CtlError::io(format!("lstat {}", dir.display()), err));
        }
    }

    let c_path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| CtlError::InvalidPath {
        path: dir.display().to_string(),
        reason: "directory path contains NUL byte".into(),
    })?;

    // SAFETY: `c_path` is a NUL-terminated path; `O_DIRECTORY | O_NOFOLLOW` refuses symlinks atomically.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(CtlError::SymlinkRefused(dir.to_path_buf()));
        }
        return Err(CtlError::io(format!("open dir {}", dir.display()), err));
    }
    // SAFETY: `raw_fd` is a newly opened valid file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    // SAFETY: `libc::stat` is a plain C POD struct where all-zeros is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is open and `st` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(CtlError::io(
            format!("fstat {}", dir.display()),
            std::io::Error::last_os_error(),
        ));
    }

    let expected_uid = current_euid();
    let uid = st.st_uid;
    let mode = u32::from(st.st_mode as u16) & 0o7777;
    if uid != expected_uid {
        return Err(CtlError::InsecurePermissions {
            path: dir.to_path_buf(),
            mode,
            uid,
            expected_uid,
            reason: "socket directory is not owned by the current effective user".into(),
        });
    }
    if mode & 0o077 != 0 {
        // Auto-tighten user-owned directory via fchmod on the verified O_NOFOLLOW fd.
        // SAFETY: `fd` refers to the verified user-owned non-symlink directory.
        if unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) } != 0 {
            return Err(CtlError::io(
                format!("fchmod 0700 {}", dir.display()),
                std::io::Error::last_os_error(),
            ));
        }
    }
    Ok(())
}

/// Verifies a socket parent directory via `lstat`: non-symlink, directory, owned by `geteuid()`, `0700`.
pub fn verify_socket_dir(dir: &Path) -> Result<(), CtlError> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|err| CtlError::io(format!("lstat {}", dir.display()), err))?;
    if meta.file_type().is_symlink() {
        return Err(CtlError::SymlinkRefused(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(CtlError::InvalidPath {
            path: dir.display().to_string(),
            reason: "socket parent is not a directory".into(),
        });
    }
    let expected_uid = current_euid();
    let uid = meta.uid();
    let mode = meta.mode() & 0o7777;
    if uid != expected_uid {
        return Err(CtlError::InsecurePermissions {
            path: dir.to_path_buf(),
            mode,
            uid,
            expected_uid,
            reason: "socket directory is not owned by the current effective user".into(),
        });
    }
    if mode & 0o077 != 0 {
        return Err(CtlError::InsecurePermissions {
            path: dir.to_path_buf(),
            mode,
            uid,
            expected_uid,
            reason: "socket directory exposes group or world permission bits (must be 0700)".into(),
        });
    }
    Ok(())
}

/// Verifies an existing socket path via `lstat`: non-symlink, `S_IFSOCK`, owned by `geteuid()`, `0600`.
pub fn verify_socket_file(path: &Path) -> Result<(), CtlError> {
    validate_socket_path(path)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        verify_socket_dir(parent)?;
    }

    let meta = fs::symlink_metadata(path)
        .map_err(|err| CtlError::io(format!("lstat {}", path.display()), err))?;
    if meta.file_type().is_symlink() {
        return Err(CtlError::SymlinkRefused(path.to_path_buf()));
    }
    if !meta.file_type().is_socket() {
        return Err(CtlError::InvalidPath {
            path: path.display().to_string(),
            reason: "path exists and is not a Unix domain socket".into(),
        });
    }
    let expected_uid = current_euid();
    let uid = meta.uid();
    let mode = meta.mode() & 0o7777;
    if uid != expected_uid {
        return Err(CtlError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
            uid,
            expected_uid,
            reason: "socket is not owned by the current effective user".into(),
        });
    }
    if mode & 0o077 != 0 {
        return Err(CtlError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
            uid,
            expected_uid,
            reason: "socket exposes group or world permission bits (must be 0600)".into(),
        });
    }
    Ok(())
}

/// Sets `SO_NOSIGPIPE = 1` on macOS sockets to prevent `SIGPIPE` on broken peer writes.
pub fn set_nosigpipe(fd: std::os::fd::RawFd) -> Result<(), CtlError> {
    #[cfg(target_os = "macos")]
    {
        let on: libc::c_int = 1;
        // SAFETY: `on` is a valid `c_int` matching `SO_NOSIGPIPE`.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(CtlError::io(
                "setsockopt(SO_NOSIGPIPE)",
                std::io::Error::last_os_error(),
            ));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = fd;
    }
    Ok(())
}

fn acquire_lock_file(lock_path: &Path) -> Result<File, CtlError> {
    let c_path = CString::new(lock_path.as_os_str().as_bytes()).map_err(|_| {
        CtlError::InvalidPath {
            path: lock_path.display().to_string(),
            reason: "lock path contains NUL byte".into(),
        }
    })?;

    // SAFETY: `c_path` is NUL-terminated; `O_NOFOLLOW` refuses symlinks; mode is `0o600`.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(CtlError::SymlinkRefused(lock_path.to_path_buf()));
        }
        return Err(CtlError::io(
            format!("open lock {}", lock_path.display()),
            err,
        ));
    }
    // SAFETY: `raw_fd` is a newly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(raw_fd) };

    // SAFETY: `file` is open; `fchmod` ensures `0600` even if the file pre-existed.
    let _ = unsafe { libc::fchmod(file.as_raw_fd(), 0o600) };

    // SAFETY: `LOCK_EX | LOCK_NB` acquires an exclusive non-blocking advisory lock.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(CtlError::InvalidPath {
            path: lock_path.display().to_string(),
            reason: "another listener holds the exclusive socket lock".into(),
        });
    }
    Ok(file)
}

/// Hardened `0700`/`0600` `AF_UNIX` server listener holding an exclusive `flock` lockfile.
pub struct CtlUnixListener {
    listener: UnixListener,
    path: PathBuf,
    _lock_file: File,
    policy: PeerAuthPolicy,
}

impl CtlUnixListener {
    /// Binds a `0600` `AF_UNIX` socket inside a verified `0700` directory with default peer auth.
    pub fn bind(path: &Path) -> Result<Self, CtlError> {
        Self::bind_with_policy(path, PeerAuthPolicy::default())
    }

    /// Binds a `0600` `AF_UNIX` socket with an explicit [`PeerAuthPolicy`].
    pub fn bind_with_policy(path: &Path, policy: PeerAuthPolicy) -> Result<Self, CtlError> {
        validate_socket_path(path)?;
        let parent = path.parent().ok_or_else(|| CtlError::InvalidPath {
            path: path.display().to_string(),
            reason: "socket path has no parent directory".into(),
        })?;
        ensure_socket_dir(parent)?;

        let lock_path = parent.join(DEFAULT_LOCK_NAME);
        let lock_file = acquire_lock_file(&lock_path)?;

        // Check if an entry already exists at `path`.
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CtlError::SymlinkRefused(path.to_path_buf()));
                }
                if !meta.file_type().is_socket() {
                    return Err(CtlError::InvalidPath {
                        path: path.display().to_string(),
                        reason: "refusing to overwrite non-socket file".into(),
                    });
                }
                // Only unlink if the socket is genuinely stale (no live listener).
                match UnixStream::connect(path) {
                    Ok(_) => {
                        return Err(CtlError::InvalidPath {
                            path: path.display().to_string(),
                            reason: "socket is already in use by an active listener".into(),
                        });
                    }
                    Err(_) => {
                        fs::remove_file(path).map_err(|err| {
                            CtlError::io(format!("unlink stale socket {}", path.display()), err)
                        })?;
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(CtlError::io(format!("lstat {}", path.display()), err));
            }
        }

        let listener = {
            let _guard = UMASK_LOCK.lock().map_err(|_| CtlError::LockPoisoned)?;
            // SAFETY: `umask()` is serialized by `UMASK_LOCK` and restored immediately.
            let prev = unsafe { libc::umask(0o077) };
            let bound = UnixListener::bind(path);
            // SAFETY: restores the prior process umask under `UMASK_LOCK`.
            unsafe { libc::umask(prev) };
            bound.map_err(|err| CtlError::io(format!("bind {}", path.display()), err))?
        };

        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| CtlError::io(format!("chmod 0600 {}", path.display()), err))?;
        verify_socket_file(path)?;

        Ok(Self {
            listener,
            path: path.to_path_buf(),
            _lock_file: lock_file,
            policy,
        })
    }

    /// Returns the bound socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the underlying raw file descriptor for `kqueue`/`poll(2)` integration.
    #[must_use]
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.listener.as_raw_fd()
    }

    /// Toggles non-blocking mode on the listener socket.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), CtlError> {
        self.listener
            .set_nonblocking(nonblocking)
            .map_err(|err| CtlError::io(format!("set_nonblocking {}", self.path.display()), err))
    }

    /// Accepts one connection, sets `SO_NOSIGPIPE`, and runs fail-closed peer authentication.
    pub fn accept_verified(&self) -> Result<(UnixStream, VerifiedPeer), CtlError> {
        let (stream, _addr) = self
            .listener
            .accept()
            .map_err(|err| CtlError::io(format!("accept {}", self.path.display()), err))?;
        set_nosigpipe(stream.as_raw_fd())?;
        let peer = verify_peer_with_policy(stream.as_raw_fd(), &self.policy)?;
        Ok((stream, peer))
    }
}

impl Drop for CtlUnixListener {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
            && !meta.file_type().is_symlink()
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Connects to a verified `0600` `AF_UNIX` socket, sets `SO_NOSIGPIPE` and timeouts,
/// and runs mutual fail-closed peer authentication before reading byte 0.
pub fn connect_verified(
    path: &Path,
    timeout: Duration,
) -> Result<(UnixStream, VerifiedPeer), CtlError> {
    connect_verified_with_policy(path, timeout, &PeerAuthPolicy::default())
}

/// Connects to a verified `0600` `AF_UNIX` socket with an explicit [`PeerAuthPolicy`].
pub fn connect_verified_with_policy(
    path: &Path,
    timeout: Duration,
    policy: &PeerAuthPolicy,
) -> Result<(UnixStream, VerifiedPeer), CtlError> {
    verify_socket_file(path)?;
    let stream = UnixStream::connect(path)
        .map_err(|err| CtlError::io(format!("connect {}", path.display()), err))?;
    set_nosigpipe(stream.as_raw_fd())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| CtlError::io("set_read_timeout", err))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| CtlError::io("set_write_timeout", err))?;
    let peer = verify_peer_with_policy(stream.as_raw_fd(), policy)?;
    Ok((stream, peer))
}
