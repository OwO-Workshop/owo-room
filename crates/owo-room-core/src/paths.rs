//! Hardened runtime, config, and Unix domain socket path resolution for OwO Room.
//!
//! Enforces `0700` directory permissions, `O_DIRECTORY | O_NOFOLLOW` symlink rejection,
//! and automatic fallback when the primary `AF_UNIX` socket path exceeds macOS's
//! 103-byte `sun_path` limit (`SUN_LEN <= 103`).

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

/// Maximum byte length of a macOS `sockaddr_un.sun_path` (excluding the NUL terminator).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

/// Environment variable overriding `$HOME` for OwO Room path resolution (used in tests/isolation).
pub const ENV_ROOM_HOME: &str = "OWO_ROOM_HOME";

/// Environment variable overriding `~/.config/owo` (matches `owo-control`).
pub const ENV_CONFIG_DIR: &str = "OWO_CONFIG_DIR";

/// Default display string for the control socket path in `room.toml`.
pub const DEFAULT_CONTROL_SOCKET_DISPLAY: &str =
    "~/Library/Application Support/owo/room/control.sock";

/// Errors returned by hardened path resolution and directory operations.
#[derive(Debug, Error)]
pub enum PathError {
    /// Required environment variable (`HOME`) is missing.
    #[error("required environment variable {name} is not set")]
    MissingEnv { name: &'static str },

    /// A path is relative, empty, contains `..`, NUL, or control characters.
    #[error("invalid path ({reason}): {path}")]
    InvalidPath { path: String, reason: &'static str },

    /// A symlink was encountered where a real directory or regular file is required.
    #[error("refusing to traverse or open symlink: {}", path.display())]
    SymlinkRejected { path: PathBuf },

    /// An existing path component is not a directory.
    #[error("expected directory at {}", path.display())]
    NotADirectory { path: PathBuf },

    /// Resolved Unix domain socket path exceeds `MAX_UNIX_SOCKET_PATH_BYTES` even after fallback.
    #[error(
        "Unix socket path ({len} bytes) exceeds {max}-byte SUN_LEN limit: {}",
        path.display()
    )]
    SocketPathTooLong {
        path: PathBuf,
        len: usize,
        max: usize,
    },

    /// Underlying OS I/O error.
    #[error("filesystem error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Resolved filesystem locations for `libexec/owo-roomd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPaths {
    home: PathBuf,
    config_dir_override: Option<PathBuf>,
    fallback_temp_dir: Option<PathBuf>,
}

impl RoomPaths {
    /// Resolves paths from `OWO_ROOM_HOME` (else `HOME`) and optional `OWO_CONFIG_DIR`.
    pub fn from_env() -> Result<Self, PathError> {
        let raw_home = std::env::var_os(ENV_ROOM_HOME)
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
            .ok_or(PathError::MissingEnv { name: "HOME" })?;
        let home = validate_abs_path(raw_home)?;

        let config_dir_override = std::env::var_os(ENV_CONFIG_DIR)
            .filter(|v| !v.is_empty())
            .map(validate_abs_path)
            .transpose()?;

        Ok(Self {
            home,
            config_dir_override,
            fallback_temp_dir: None,
        })
    }

    /// Creates a `RoomPaths` rooted at an explicit directory (for tests or alternate homes).
    pub fn rooted_at(home: impl Into<PathBuf>) -> Result<Self, PathError> {
        let home = validate_abs_path(home.into().into_os_string())?;
        Ok(Self {
            home,
            config_dir_override: None,
            fallback_temp_dir: None,
        })
    }

    /// Overrides the `~/.config/owo` directory.
    pub fn with_config_dir(mut self, dir: impl Into<PathBuf>) -> Result<Self, PathError> {
        self.config_dir_override = Some(validate_abs_path(dir.into().into_os_string())?);
        Ok(self)
    }

    /// Overrides the short fallback directory used when the primary socket path exceeds 103 bytes.
    pub fn with_fallback_temp_dir(mut self, dir: impl Into<PathBuf>) -> Result<Self, PathError> {
        self.fallback_temp_dir = Some(validate_abs_path(dir.into().into_os_string())?);
        Ok(self)
    }

    /// Validated home root (`OWO_ROOM_HOME` or `$HOME`).
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// `~/.config/owo` (or `OWO_CONFIG_DIR`).
    #[must_use]
    pub fn config_dir(&self) -> PathBuf {
        self.config_dir_override
            .clone()
            .unwrap_or_else(|| self.home.join(".config").join("owo"))
    }

    /// `~/.config/owo/room.toml`.
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config_dir().join("room.toml")
    }

    /// `~/Library/Application Support/owo/room`.
    #[must_use]
    pub fn runtime_dir(&self) -> PathBuf {
        self.home
            .join("Library")
            .join("Application Support")
            .join("owo")
            .join("room")
    }

    /// Primary control socket path (`~/Library/Application Support/owo/room/control.sock`).
    #[must_use]
    pub fn primary_control_socket_path(&self) -> PathBuf {
        self.runtime_dir().join("control.sock")
    }

    /// Resolves the active `AF_UNIX` control socket path, falling back to a short per-user
    /// temporary directory when the primary path exceeds macOS's 103-byte `SUN_LEN` cap.
    pub fn control_socket_path(&self) -> Result<PathBuf, PathError> {
        let primary = self.primary_control_socket_path();
        if socket_path_fits(&primary) {
            return Ok(primary);
        }

        let fallback_base = self
            .fallback_temp_dir
            .clone()
            .or_else(darwin_user_temp_dir)
            .unwrap_or_else(std::env::temp_dir);

        let uid = current_euid();
        let candidate = fallback_base
            .join(format!("owo-room-{uid}"))
            .join("control.sock");
        if socket_path_fits(&candidate) {
            return Ok(candidate);
        }

        let short_candidate = fallback_base.join(format!("or-{uid}.sock"));
        if socket_path_fits(&short_candidate) {
            return Ok(short_candidate);
        }

        Err(PathError::SocketPathTooLong {
            len: short_candidate.as_os_str().as_bytes().len(),
            max: MAX_UNIX_SOCKET_PATH_BYTES,
            path: short_candidate,
        })
    }

    /// Resolves an optional `control_socket_path` from `room.toml` (expanding `~/` against `home`).
    ///
    /// If `configured` is `None` or equals [`DEFAULT_CONTROL_SOCKET_DISPLAY`], applies the
    /// `SUN_LEN <= 103` fallback automatically. Explicit custom paths that exceed 103 bytes
    /// fail closed with [`PathError::SocketPathTooLong`].
    pub fn resolve_control_socket(&self, configured: Option<&str>) -> Result<PathBuf, PathError> {
        let Some(raw) = configured else {
            return self.control_socket_path();
        };
        if raw == DEFAULT_CONTROL_SOCKET_DISPLAY {
            return self.control_socket_path();
        }
        let expanded = expand_safe_path(&self.home, raw)?;
        if !socket_path_fits(&expanded) {
            return Err(PathError::SocketPathTooLong {
                len: expanded.as_os_str().as_bytes().len(),
                max: MAX_UNIX_SOCKET_PATH_BYTES,
                path: expanded,
            });
        }
        Ok(expanded)
    }
}

/// Returns `true` when `path` fits inside macOS's 103-byte `sun_path` limit.
#[must_use]
pub fn socket_path_fits(path: &Path) -> bool {
    path.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES
}

/// Validates a `room.schema.json` `safePath` string (`~/...` or `/...`, 2..=512 bytes,
/// no control chars, no trailing whitespace/slash, no `//`, no `..` traversal).
pub(crate) fn validate_safe_path_str(raw: &str) -> Result<(), &'static str> {
    if raw.len() < 2 || raw.len() > 512 {
        return Err("length must be in 2..=512");
    }
    if !(raw.starts_with("~/") || raw.starts_with('/')) {
        return Err("must start with '~/' or '/'");
    }
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("must not contain control characters");
    }
    if let Some(&last) = raw.as_bytes().last()
        && (last <= 0x20 || last == 0x7f || last == b'/')
    {
        return Err("must not end with whitespace, control char, or '/'");
    }
    if raw.contains("//") {
        return Err("must not contain '//'");
    }
    if raw.split('/').any(|seg| seg == "..") {
        return Err("must not contain '..' traversal");
    }
    Ok(())
}

/// Expands a `safePath` (`~/...` or `/...`) against `home`, rejecting `..`, `//`, and control chars.
pub fn expand_safe_path(home: &Path, raw: &str) -> Result<PathBuf, PathError> {
    validate_safe_path_str(raw).map_err(|reason| PathError::InvalidPath {
        path: raw.to_string(),
        reason,
    })?;

    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    };

    validate_abs_path(expanded.into_os_string())
}

/// Ensures `path` exists as a real directory with mode `0700`, rejecting symlinks along the path
/// and opening the final directory with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
pub fn ensure_dir_0700(path: &Path) -> Result<OwnedFd, PathError> {
    validate_abs_path(path.as_os_str().to_os_string())?;

    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                cur.push(Path::new("/"));
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            if !is_macos_system_root_symlink(&cur) {
                                return Err(PathError::SymlinkRejected { path: cur });
                            }
                        } else if !meta.is_dir() {
                            return Err(PathError::NotADirectory { path: cur });
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        let mut builder = DirBuilder::new();
                        builder.mode(0o700);
                        if let Err(create_err) = builder.create(&cur)
                            && create_err.kind() != io::ErrorKind::AlreadyExists
                        {
                            return Err(PathError::Io {
                                path: cur,
                                source: create_err,
                            });
                        }
                    }
                    Err(err) => {
                        return Err(PathError::Io {
                            path: cur,
                            source: err,
                        });
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(PathError::InvalidPath {
                    path: path.display().to_string(),
                    reason: "must not contain '..' or unsupported prefix",
                });
            }
        }
    }

    let fd = open_dir_nofollow(path)?;

    // Tighten permissions on the opened descriptor itself (race-free `fchmod`).
    // SAFETY: `fd` is a valid open directory file descriptor owned by this function.
    let rc = unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) };
    if rc != 0 {
        return Err(PathError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }

    Ok(fd)
}

/// Opens an existing directory strictly with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`,
/// failing closed if the target or any non-system parent component is a symlink.
pub fn open_dir_nofollow(path: &Path) -> Result<OwnedFd, PathError> {
    validate_abs_path(path.as_os_str().to_os_string())?;
    verify_no_symlink_ancestors(path)?;

    let c_path = path_to_cstring(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated C string; flags do not include `O_CREAT`.
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ELOOP) => Err(PathError::SymlinkRejected {
                path: path.to_path_buf(),
            }),
            Some(libc::ENOTDIR) => Err(PathError::NotADirectory {
                path: path.to_path_buf(),
            }),
            _ => Err(PathError::Io {
                path: path.to_path_buf(),
                source: err,
            }),
        };
    }

    // SAFETY: `raw_fd` is a newly opened, valid file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

/// Verifies that no existing component of `path` (other than macOS's root `/var`, `/tmp`, `/etc`
/// symlinks to `private/*`) is a symlink.
pub(crate) fn verify_no_symlink_ancestors(path: &Path) -> Result<(), PathError> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => cur.push(Path::new("/")),
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        if !is_macos_system_root_symlink(&cur) {
                            return Err(PathError::SymlinkRejected { path: cur });
                        }
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                    Err(err) => {
                        return Err(PathError::Io {
                            path: cur,
                            source: err,
                        });
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(PathError::InvalidPath {
                    path: path.display().to_string(),
                    reason: "must not contain '..' or unsupported prefix",
                });
            }
        }
    }
    Ok(())
}

/// Queries macOS `confstr(_CS_DARWIN_USER_TEMP_DIR)` for the per-user private temp directory.
#[must_use]
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    // SAFETY: `confstr` with `(null, 0)` returns the required buffer size including NUL.
    let len = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` has length `len` matching the size reported by `confstr`.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
        )
    };
    if written == 0 || written > buf.len() {
        return None;
    }
    // Trim trailing NUL and any trailing slashes.
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let mut slice = &buf[..end];
    while slice.len() > 1 && slice.ends_with(b"/") {
        slice = &slice[..slice.len() - 1];
    }
    if slice.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(slice)))
}

fn is_macos_system_root_symlink(path: &Path) -> bool {
    let expected_target = match path.to_str() {
        Some("/var") => "private/var",
        Some("/tmp") => "private/tmp",
        Some("/etc") => "private/etc",
        _ => return false,
    };
    fs::read_link(path)
        .map(|target| target == Path::new(expected_target))
        .unwrap_or(false)
}

fn validate_abs_path(raw: OsString) -> Result<PathBuf, PathError> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return Err(PathError::InvalidPath {
            path: String::new(),
            reason: "path is empty",
        });
    }
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(PathError::InvalidPath {
            path: raw.to_string_lossy().into_owned(),
            reason: "path contains control or NUL characters",
        });
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "path must be absolute",
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(PathError::InvalidPath {
                path: path.display().to_string(),
                reason: "path must not contain '..'",
            });
        }
    }
    Ok(path)
}

pub(crate) fn path_to_cstring(path: &Path) -> Result<CString, PathError> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| PathError::InvalidPath {
        path: path.display().to_string(),
        reason: "path contains interior NUL byte",
    })
}

fn current_euid() -> u32 {
    // SAFETY: `geteuid()` is always safe and cannot fail.
    unsafe { libc::geteuid() }
}

static ATOMIC_WRITE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `bytes` to `path` with strict `0600` permissions and `O_NOFOLLOW`
/// symlink protection, anchored to the parent directory descriptor.
pub fn write_atomic_0600_bytes(path: &Path, bytes: &[u8]) -> Result<(), PathError> {
    let parent = path.parent().ok_or_else(|| PathError::InvalidPath {
        path: path.display().to_string(),
        reason: "file path has no parent directory",
    })?;
    let file_name =
        path.file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| PathError::InvalidPath {
                path: path.display().to_string(),
                reason: "file path has no valid UTF-8 filename",
            })?;
    let c_target_name = CString::new(file_name).map_err(|_| PathError::InvalidPath {
        path: path.display().to_string(),
        reason: "filename contains interior NUL byte",
    })?;

    // Anchor all subsequent syscalls to `parent_fd` (opened with O_DIRECTORY | O_NOFOLLOW)
    // so an ancestor symlink swap cannot redirect the write or rename.
    let parent_fd = open_dir_nofollow(parent)?;
    reject_symlink_at(&parent_fd, &c_target_name, path)?;

    let seq = ATOMIC_WRITE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(&tmp_name);
    let c_tmp_name = CString::new(tmp_name).map_err(|_| PathError::InvalidPath {
        path: tmp_path.display().to_string(),
        reason: "temp filename contains interior NUL byte",
    })?;

    // SAFETY: `parent_fd` is a valid dir fd, `c_tmp_name` is NUL-terminated, mode `0o600` is passed.
    let raw_fd = unsafe {
        libc::openat(
            parent_fd.as_raw_fd(),
            c_tmp_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        return Err(PathError::Io {
            path: tmp_path,
            source: io::Error::last_os_error(),
        });
    }

    // SAFETY: `raw_fd` was just created exclusively by `openat` above.
    let mut tmp_file = unsafe { File::from_raw_fd(raw_fd) };
    let mut guard = TempFileGuard {
        dir_fd: &parent_fd,
        name: &c_tmp_name,
        armed: true,
    };

    // Enforce exact 0600 on the descriptor regardless of process umask.
    tmp_file
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|source| PathError::Io {
            path: tmp_path.clone(),
            source,
        })?;

    tmp_file
        .write_all(bytes)
        .and_then(|()| tmp_file.sync_all())
        .map_err(|source| PathError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    drop(tmp_file);

    reject_symlink_at(&parent_fd, &c_target_name, path)?;

    // SAFETY: `parent_fd` is a valid dir fd and both names are NUL-terminated relative filenames.
    let rename_rc = unsafe {
        libc::renameat(
            parent_fd.as_raw_fd(),
            c_tmp_name.as_ptr(),
            parent_fd.as_raw_fd(),
            c_target_name.as_ptr(),
        )
    };
    if rename_rc != 0 {
        return Err(PathError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }
    guard.armed = false;

    // Best-effort directory fsync for crash durability; ignore EINVAL/ENOTSUP on special FSes.
    // SAFETY: `parent_fd` is a valid open directory file descriptor.
    let _ = unsafe { libc::fsync(parent_fd.as_raw_fd()) };

    Ok(())
}

fn reject_symlink_at(
    dir_fd: &OwnedFd,
    name: &CString,
    display_path: &Path,
) -> Result<(), PathError> {
    let mut stat_buf = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `dir_fd` is open, `name` is NUL-terminated, and `stat_buf` is valid writable memory.
    let (rc, st_mode) = unsafe {
        let rc = libc::fstatat(
            dir_fd.as_raw_fd(),
            name.as_ptr(),
            stat_buf.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
        let mode = if rc == 0 {
            stat_buf.assume_init().st_mode
        } else {
            0
        };
        (rc, mode)
    };
    if rc == 0 && (st_mode & libc::S_IFMT) == libc::S_IFLNK {
        return Err(PathError::SymlinkRejected {
            path: display_path.to_path_buf(),
        });
    }
    Ok(())
}

struct TempFileGuard<'a> {
    dir_fd: &'a OwnedFd,
    name: &'a CString,
    armed: bool,
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `self.dir_fd` outlives `guard` and `self.name` is NUL-terminated.
            let _ = unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self, io::Error> {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!(
                "owo-room-paths-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&base)?;
            Ok(Self(base))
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
    fn ensure_dir_0700_creates_private_directory() -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("mode0700")?;
        let nested = root.path().join("a").join("b");
        let _fd = ensure_dir_0700(&nested)?;
        let mode = fs::metadata(&nested)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        Ok(())
    }

    #[test]
    fn ensure_dir_0700_rejects_symlinked_target_and_parent()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("symlink")?;
        let real_dir = root.path().join("real");
        fs::create_dir(&real_dir)?;
        let link_dir = root.path().join("link");
        symlink(&real_dir, &link_dir)?;

        let target_res = ensure_dir_0700(&link_dir);
        assert!(matches!(target_res, Err(PathError::SymlinkRejected { .. })));

        let child_res = ensure_dir_0700(&link_dir.join("child"));
        assert!(matches!(child_res, Err(PathError::SymlinkRejected { .. })));

        let open_res = open_dir_nofollow(&link_dir);
        assert!(matches!(open_res, Err(PathError::SymlinkRejected { .. })));
        Ok(())
    }

    #[test]
    fn control_socket_falls_back_when_primary_exceeds_103_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let long_home = PathBuf::from(format!("/{}", "a".repeat(80)));
        let short_fallback = PathBuf::from("/tmp/or-fb");
        let paths = RoomPaths::rooted_at(&long_home)?.with_fallback_temp_dir(&short_fallback)?;

        let primary = paths.primary_control_socket_path();
        assert!(
            primary.as_os_str().as_bytes().len() > MAX_UNIX_SOCKET_PATH_BYTES,
            "primary path must exceed 103 bytes for this test"
        );

        let resolved = paths.control_socket_path()?;
        let expected_dir = format!("owo-room-{}", current_euid());
        assert_eq!(
            resolved,
            short_fallback.join(expected_dir).join("control.sock")
        );
        assert!(socket_path_fits(&resolved));
        Ok(())
    }

    #[test]
    fn control_socket_keeps_primary_when_within_103_bytes() -> Result<(), Box<dyn std::error::Error>>
    {
        let paths = RoomPaths::rooted_at("/opt/owo-test")?;
        let resolved = paths.control_socket_path()?;
        assert_eq!(
            resolved,
            PathBuf::from("/opt/owo-test/Library/Application Support/owo/room/control.sock")
        );
        assert!(socket_path_fits(&resolved));
        Ok(())
    }

    #[test]
    fn expand_safe_path_rejects_traversal_and_double_slash() {
        let home = Path::new("/opt/owo-test");
        assert!(expand_safe_path(home, "~/../etc/passwd").is_err());
        assert!(expand_safe_path(home, "/var//run/room.sock").is_err());
        assert!(expand_safe_path(home, "relative/path.sock").is_err());
        assert!(expand_safe_path(home, "/trailing/slash/").is_err());
        assert_eq!(
            expand_safe_path(home, "~/Library/Application Support/owo/room/control.sock").ok(),
            Some(PathBuf::from(
                "/opt/owo-test/Library/Application Support/owo/room/control.sock"
            ))
        );
    }
}
