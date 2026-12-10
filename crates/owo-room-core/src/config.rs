//! Fail-closed configuration loading, validation, and atomic `0600` persistence for
//! `~/.config/owo/room.toml` (validated against `.owo-spec/schemas/v1/room.schema.json`).

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::paths::{
    DEFAULT_CONTROL_SOCKET_DISPLAY, PathError, open_dir_nofollow, path_to_cstring,
    validate_safe_path_str, verify_no_symlink_ancestors,
};
use crate::{
    ALLOW_UNAPPROVED_REMOTE_INPUT, REQUIRE_KNOCKING_ROOM, REQUIRE_VISIBLE_REC_INDICATOR,
    ZERO_CLOUD_RELAY, ZERO_IDLE_PORTS,
};

/// Required `schema_version` value in `~/.config/owo/room.toml`.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted size of `room.toml` in bytes (64 KiB) before parsing.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Default universal join-link base URL.
pub const DEFAULT_JOIN_LINK_BASE_URL: &str = "https://owoworkshop.dev/room";

/// Default macOS Keychain service name for optional BYO TURN credentials.
pub const DEFAULT_TURN_KEYCHAIN_SERVICE: &str = "dev.constdecimalserrno.owo-room.turn";

static ATOMIC_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Typed fail-closed errors for `room.toml` loading, validation, and atomic writes.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Config file exceeds the 64 KiB cap.
    #[error("config file size ({size} bytes) exceeds {max}-byte limit")]
    TooLarge { size: u64, max: u64 },

    /// Config path or one of its ancestors is a symlink.
    #[error("refusing to load or write symlinked config path: {}", path.display())]
    SymlinkRejected { path: PathBuf },

    /// Config path is not a regular file (e.g. directory, FIFO, socket).
    #[error("config path is not a regular file: {}", path.display())]
    NotARegularFile { path: PathBuf },

    /// Config file is not valid UTF-8.
    #[error("config file is not valid UTF-8: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),

    /// TOML syntax or `deny_unknown_fields` deserialization failure.
    #[error("invalid room.toml: {0}")]
    Parse(#[from] toml::de::Error),

    /// TOML serialization failure.
    #[error("failed to serialize room.toml: {0}")]
    Serialize(#[from] toml::ser::Error),

    /// Semantic / schema validation failure.
    #[error("config validation failed for `{field}`: {reason}")]
    Validation { field: &'static str, reason: String },

    /// Path hardening failure.
    #[error(transparent)]
    Path(#[from] PathError),

    /// Underlying OS I/O error.
    #[error("config I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Top-level configuration matching `.owo-spec/schemas/v1/room.schema.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomConfig {
    /// Must be `1`.
    pub schema_version: u32,

    /// Hard invariant: must be `true`.
    #[serde(default = "default_true")]
    pub zero_idle_ports: bool,

    /// Hard invariant: must be `true`.
    #[serde(default = "default_true")]
    pub zero_cloud_relay: bool,

    /// `0600` `AF_UNIX` control socket path (`safePath`).
    #[serde(default = "default_control_socket_path")]
    pub control_socket_path: String,

    /// User-controlled session ingress mode.
    #[serde(default)]
    pub ingress: IngressConfig,

    /// Direct P2P WebRTC room session caps and idle shutdown.
    #[serde(default)]
    pub session: SessionConfig,

    /// Knocking-room admission queue bounds.
    #[serde(default)]
    pub lobby: LobbyConfig,

    /// Optional BYO TURN/STUN config (zero plaintext secrets).
    #[serde(default)]
    pub turn: TurnConfig,

    /// `OwO Speak` visible `REC` broadcast settings.
    #[serde(default)]
    pub owo_speak_rec_broadcast: SpeakRecBroadcastConfig,

    /// Opt-in Phase 3 terminal co-working settings.
    #[serde(default)]
    pub coworking: CoworkingConfig,
}

impl Default for RoomConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            zero_idle_ports: ZERO_IDLE_PORTS,
            zero_cloud_relay: ZERO_CLOUD_RELAY,
            control_socket_path: default_control_socket_path(),
            ingress: IngressConfig::default(),
            session: SessionConfig::default(),
            lobby: LobbyConfig::default(),
            turn: TurnConfig::default(),
            owo_speak_rec_broadcast: SpeakRecBroadcastConfig::default(),
            coworking: CoworkingConfig::default(),
        }
    }
}

/// Ephemeral session ingress reachability mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IngressMode {
    Funnel,
    #[default]
    Serve,
    Lan,
    Custom,
}

/// `[ingress]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngressConfig {
    #[serde(default)]
    pub mode: IngressMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

/// `[session]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    #[serde(default = "default_max_peers")]
    pub max_peers: u8,
    #[serde(default = "default_true")]
    pub require_knocking_room: bool,
    #[serde(default = "default_idle_shutdown_secs")]
    pub idle_shutdown_secs: u32,
    #[serde(default = "default_join_link_base_url")]
    pub join_link_base_url: String,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_peers: default_max_peers(),
            require_knocking_room: REQUIRE_KNOCKING_ROOM,
            idle_shutdown_secs: default_idle_shutdown_secs(),
            join_link_base_url: default_join_link_base_url(),
        }
    }
}

/// `[lobby]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LobbyConfig {
    #[serde(default = "default_rate_limit_per_min")]
    pub rate_limit_per_min: u16,
    #[serde(default = "default_max_pending_knocks")]
    pub max_pending_knocks: u16,
    #[serde(default = "default_knock_ttl_secs")]
    pub knock_ttl_secs: u16,
}

impl Default for LobbyConfig {
    fn default() -> Self {
        Self {
            rate_limit_per_min: default_rate_limit_per_min(),
            max_pending_knocks: default_max_pending_knocks(),
            knock_ttl_secs: default_knock_ttl_secs(),
        }
    }
}

/// `[turn]` section (non-secret metadata only; credentials live in macOS Keychain).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default = "default_turn_keychain_service")]
    pub credential_keychain_service: String,
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            urls: Vec::new(),
            username: None,
            credential_keychain_service: default_turn_keychain_service(),
        }
    }
}

/// `[owo_speak_rec_broadcast]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeakRecBroadcastConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub require_visible_indicator: bool,
    #[serde(default)]
    pub auto_rec_on_session_start: bool,
}

impl Default for SpeakRecBroadcastConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            require_visible_indicator: REQUIRE_VISIBLE_REC_INDICATOR,
            auto_rec_on_session_start: false,
        }
    }
}

/// Default shared terminal pane mode for Phase 3 co-working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoworkingDefaultMode {
    #[default]
    Off,
    ReadOnly,
}

/// `[coworking]` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoworkingConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub default_mode: CoworkingDefaultMode,
    #[serde(default)]
    pub allow_unapproved_remote_input: bool,
    #[serde(default = "default_max_shared_panes")]
    pub max_shared_panes: u8,
}

impl Default for CoworkingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            default_mode: CoworkingDefaultMode::Off,
            allow_unapproved_remote_input: ALLOW_UNAPPROVED_REMOTE_INPUT,
            max_shared_panes: default_max_shared_panes(),
        }
    }
}

impl RoomConfig {
    /// Parses and validates a `room.toml` string, rejecting inputs larger than [`MAX_CONFIG_BYTES`].
    pub fn parse_toml(input: &str) -> Result<Self, ConfigError> {
        let size = input.len() as u64;
        if size > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                size,
                max: MAX_CONFIG_BYTES,
            });
        }
        let cfg: Self = toml::from_str(input)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Loads and validates `room.toml` from disk, rejecting symlinks (`O_NOFOLLOW`),
    /// non-regular files, and files larger than [`MAX_CONFIG_BYTES`] before parsing.
    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        verify_no_symlink_ancestors(path).map_err(|err| match err {
            PathError::SymlinkRejected { path } => ConfigError::SymlinkRejected { path },
            other => ConfigError::Path(other),
        })?;

        let c_path = path_to_cstring(path)?;
        // O_NONBLOCK prevents hanging if `path` was replaced by a FIFO before `meta.is_file()`.
        // SAFETY: `c_path` is a valid NUL-terminated C string; flags do not include `O_CREAT`.
        let raw_fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(ConfigError::SymlinkRejected {
                    path: path.to_path_buf(),
                });
            }
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source: err,
            });
        }
        // SAFETY: `raw_fd` is newly opened and owned by `file`.
        let file = unsafe { File::from_raw_fd(raw_fd) };
        let meta = file.metadata().map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if !meta.is_file() {
            return Err(ConfigError::NotARegularFile {
                path: path.to_path_buf(),
            });
        }
        if meta.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                size: meta.len(),
                max: MAX_CONFIG_BYTES,
            });
        }

        let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_CONFIG_BYTES as usize));
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|source| ConfigError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if (buf.len() as u64) > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge {
                size: buf.len() as u64,
                max: MAX_CONFIG_BYTES,
            });
        }

        let text = String::from_utf8(buf)?;
        Self::parse_toml(&text)
    }

    /// Validates all schema constants, ranges, and URL/path invariants fail-closed.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(validation_err(
                "schema_version",
                format!(
                    "expected {CONFIG_SCHEMA_VERSION}, got {}",
                    self.schema_version
                ),
            ));
        }
        if self.zero_idle_ports != ZERO_IDLE_PORTS {
            return Err(validation_err(
                "zero_idle_ports",
                "hard invariant: must be true",
            ));
        }
        if self.zero_cloud_relay != ZERO_CLOUD_RELAY {
            return Err(validation_err(
                "zero_cloud_relay",
                "hard invariant: must be true",
            ));
        }
        validate_safe_path("control_socket_path", &self.control_socket_path)?;

        if let Some(url) = &self.ingress.public_url {
            validate_https_url("ingress.public_url", url)?;
        }
        if self.ingress.mode == IngressMode::Custom && self.ingress.public_url.is_none() {
            return Err(validation_err(
                "ingress.public_url",
                "required when ingress.mode is 'custom'",
            ));
        }

        if !(2..=16).contains(&self.session.max_peers) {
            return Err(validation_err(
                "session.max_peers",
                format!("must be in 2..=16, got {}", self.session.max_peers),
            ));
        }
        if self.session.require_knocking_room != REQUIRE_KNOCKING_ROOM {
            return Err(validation_err(
                "session.require_knocking_room",
                "hard Pillar 5 invariant: must be true",
            ));
        }
        if !(30..=86_400).contains(&self.session.idle_shutdown_secs) {
            return Err(validation_err(
                "session.idle_shutdown_secs",
                format!(
                    "must be in 30..=86400, got {}",
                    self.session.idle_shutdown_secs
                ),
            ));
        }
        validate_https_url(
            "session.join_link_base_url",
            &self.session.join_link_base_url,
        )?;

        if !(1..=120).contains(&self.lobby.rate_limit_per_min) {
            return Err(validation_err(
                "lobby.rate_limit_per_min",
                format!("must be in 1..=120, got {}", self.lobby.rate_limit_per_min),
            ));
        }
        if !(1..=64).contains(&self.lobby.max_pending_knocks) {
            return Err(validation_err(
                "lobby.max_pending_knocks",
                format!("must be in 1..=64, got {}", self.lobby.max_pending_knocks),
            ));
        }
        if !(10..=600).contains(&self.lobby.knock_ttl_secs) {
            return Err(validation_err(
                "lobby.knock_ttl_secs",
                format!("must be in 10..=600, got {}", self.lobby.knock_ttl_secs),
            ));
        }

        if self.turn.urls.len() > 8 {
            return Err(validation_err(
                "turn.urls",
                format!("at most 8 URLs allowed, got {}", self.turn.urls.len()),
            ));
        }
        let mut seen_urls = HashSet::with_capacity(self.turn.urls.len());
        for url in &self.turn.urls {
            validate_turn_url(url)?;
            if !seen_urls.insert(url.as_str()) {
                return Err(validation_err(
                    "turn.urls",
                    format!("duplicate TURN/STUN URL: {url}"),
                ));
            }
        }
        if let Some(username) = &self.turn.username {
            validate_turn_username(username)?;
        }
        validate_keychain_service(&self.turn.credential_keychain_service)?;

        if self.owo_speak_rec_broadcast.require_visible_indicator != REQUIRE_VISIBLE_REC_INDICATOR {
            return Err(validation_err(
                "owo_speak_rec_broadcast.require_visible_indicator",
                "hard invariant: must be true",
            ));
        }

        if self.coworking.allow_unapproved_remote_input != ALLOW_UNAPPROVED_REMOTE_INPUT {
            return Err(validation_err(
                "coworking.allow_unapproved_remote_input",
                "hard invariant: must be false",
            ));
        }
        if !(1..=8).contains(&self.coworking.max_shared_panes) {
            return Err(validation_err(
                "coworking.max_shared_panes",
                format!("must be in 1..=8, got {}", self.coworking.max_shared_panes),
            ));
        }

        Ok(())
    }
}

/// Atomically writes `config` to `path` with strict `0600` permissions.
///
/// Creates a unique temporary file in the same directory with `O_CREAT | O_EXCL | O_NOFOLLOW`
/// and mode `0600`, writes and `fsync`s the contents, atomically `rename`s it over `path`, and
/// `fsync`s the parent directory. On any failure, the temporary file is removed on drop.
pub fn write_atomic_0600(path: &Path, config: &RoomConfig) -> Result<(), ConfigError> {
    config.validate()?;

    let serialized = toml::to_string_pretty(config)?;
    if (serialized.len() as u64) > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge {
            size: serialized.len() as u64,
            max: MAX_CONFIG_BYTES,
        });
    }

    let parent = path.parent().ok_or_else(|| {
        ConfigError::Path(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "config path has no parent directory",
        })
    })?;
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        ConfigError::Path(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "config path has invalid filename",
        })
    })?;
    let c_target_name = CString::new(file_name).map_err(|_| {
        ConfigError::Path(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "config filename contains NUL byte",
        })
    })?;

    // Anchor all subsequent syscalls to `parent_fd` (opened with O_DIRECTORY | O_NOFOLLOW)
    // so an ancestor symlink swap cannot redirect the write or rename.
    let parent_fd: OwnedFd = open_dir_nofollow(parent).map_err(|err| match err {
        PathError::SymlinkRejected { path } => ConfigError::SymlinkRejected { path },
        other => ConfigError::Path(other),
    })?;

    reject_symlink_at(parent_fd.as_raw_fd(), &c_target_name, path)?;

    let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(&tmp_name);
    let c_tmp_name = CString::new(tmp_name).map_err(|_| {
        ConfigError::Path(PathError::InvalidPath {
            path: tmp_path.display().to_string(),
            reason: "temp filename contains NUL byte",
        })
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
        return Err(ConfigError::Io {
            path: tmp_path,
            source: io::Error::last_os_error(),
        });
    }

    let mut guard = TempFileGuard {
        dir_fd: parent_fd.as_raw_fd(),
        name: c_tmp_name.clone(),
        armed: true,
    };

    // SAFETY: `raw_fd` is newly created and owned by `tmp_file`.
    let mut tmp_file = unsafe { File::from_raw_fd(raw_fd) };

    // Explicitly enforce 0600 on the descriptor regardless of process umask.
    // SAFETY: `tmp_file` holds a valid open file descriptor.
    if unsafe { libc::fchmod(tmp_file.as_raw_fd(), 0o600) } != 0 {
        return Err(ConfigError::Io {
            path: tmp_path,
            source: io::Error::last_os_error(),
        });
    }

    tmp_file
        .write_all(serialized.as_bytes())
        .map_err(|source| ConfigError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    tmp_file.sync_all().map_err(|source| ConfigError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    drop(tmp_file);

    reject_symlink_at(parent_fd.as_raw_fd(), &c_target_name, path)?;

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
        return Err(ConfigError::Io {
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
    dir_fd: libc::c_int,
    name: &CString,
    display_path: &Path,
) -> Result<(), ConfigError> {
    let mut stat_buf: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir_fd` is open, `name` is NUL-terminated, and `stat_buf` is valid writable memory.
    let rc = unsafe {
        libc::fstatat(
            dir_fd,
            name.as_ptr(),
            &raw mut stat_buf,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 && (stat_buf.st_mode & libc::S_IFMT) == libc::S_IFLNK {
        return Err(ConfigError::SymlinkRejected {
            path: display_path.to_path_buf(),
        });
    }
    Ok(())
}

struct TempFileGuard {
    dir_fd: libc::c_int,
    name: CString,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `self.dir_fd` outlives `guard` in `write_atomic_0600` and `name` is NUL-terminated.
            unsafe {
                let _ = libc::unlinkat(self.dir_fd, self.name.as_ptr(), 0);
            }
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_control_socket_path() -> String {
    DEFAULT_CONTROL_SOCKET_DISPLAY.to_string()
}

fn default_max_peers() -> u8 {
    5
}

fn default_idle_shutdown_secs() -> u32 {
    300
}

fn default_join_link_base_url() -> String {
    DEFAULT_JOIN_LINK_BASE_URL.to_string()
}

fn default_rate_limit_per_min() -> u16 {
    10
}

fn default_max_pending_knocks() -> u16 {
    16
}

fn default_knock_ttl_secs() -> u16 {
    120
}

fn default_turn_keychain_service() -> String {
    DEFAULT_TURN_KEYCHAIN_SERVICE.to_string()
}

fn default_max_shared_panes() -> u8 {
    2
}

fn validation_err(field: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Validation {
        field,
        reason: reason.into(),
    }
}

fn validate_safe_path(field: &'static str, value: &str) -> Result<(), ConfigError> {
    validate_safe_path_str(value).map_err(|reason| validation_err(field, reason))
}

fn validate_https_url(field: &'static str, value: &str) -> Result<(), ConfigError> {
    if value.len() < 9 || value.len() > 512 {
        return Err(validation_err(field, "length must be in 9..=512"));
    }
    let Some(rest) = value.strip_prefix("https://") else {
        return Err(validation_err(field, "must start with 'https://'"));
    };
    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx..])),
        None => (rest, None),
    };
    validate_host_and_optional_port(field, authority)?;
    if let Some(path) = path_part
        && path
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'?' || b == b'#')
    {
        return Err(validation_err(
            field,
            "path must not contain whitespace, control chars, '?', or '#'",
        ));
    }
    Ok(())
}

fn validate_turn_url(value: &str) -> Result<(), ConfigError> {
    if value.len() < 6 || value.len() > 512 {
        return Err(validation_err("turn.urls", "length must be in 6..=512"));
    }
    let rest = value
        .strip_prefix("turns:")
        .or_else(|| value.strip_prefix("turn:"))
        .or_else(|| value.strip_prefix("stuns:"))
        .or_else(|| value.strip_prefix("stun:"))
        .ok_or_else(|| {
            validation_err(
                "turn.urls",
                format!("must start with turn:, turns:, stun:, or stuns:: {value}"),
            )
        })?;
    let (authority, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    validate_host_and_optional_port("turn.urls", authority)?;
    if let Some(q) = query
        && q != "transport=udp"
        && q != "transport=tcp"
    {
        return Err(validation_err(
            "turn.urls",
            "only ?transport=udp or ?transport=tcp is allowed",
        ));
    }
    Ok(())
}

fn validate_host_and_optional_port(
    field: &'static str,
    authority: &str,
) -> Result<(), ConfigError> {
    if authority.is_empty() || authority.contains('@') {
        return Err(validation_err(
            field,
            "authority must be host[:port] without embedded credentials",
        ));
    }
    let (host, port_opt) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, remainder)) = after_open.split_once(']') else {
            return Err(validation_err(field, "unterminated IPv6 bracket"));
        };
        if ipv6.is_empty()
            || !ipv6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return Err(validation_err(field, "invalid IPv6 host literal"));
        }
        let port = match remainder {
            "" => None,
            r => Some(
                r.strip_prefix(':')
                    .ok_or_else(|| validation_err(field, "unexpected characters after ']'"))?,
            ),
        };
        (ipv6, port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };

    if !authority.starts_with('[') && !is_valid_hostname(host) {
        return Err(validation_err(field, format!("invalid host: {host}")));
    }

    if let Some(port) = port_opt
        && (port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(validation_err(field, format!("invalid port: {port}")));
    }
    Ok(())
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    host.split('.').all(|label| {
        if label.is_empty() {
            return false;
        }
        let bytes = label.as_bytes();
        bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn validate_turn_username(value: &str) -> Result<(), ConfigError> {
    if value.is_empty() || value.len() > 256 {
        return Err(validation_err("turn.username", "length must be in 1..=256"));
    }
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(validation_err(
            "turn.username",
            "must not contain control characters",
        ));
    }
    if !value.chars().any(|c| !c.is_whitespace()) {
        return Err(validation_err(
            "turn.username",
            "must contain at least one non-whitespace character",
        ));
    }
    Ok(())
}

fn validate_keychain_service(value: &str) -> Result<(), ConfigError> {
    if value.is_empty() || value.len() > 256 {
        return Err(validation_err(
            "turn.credential_keychain_service",
            "length must be in 1..=256",
        ));
    }
    let bytes = value.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return Err(validation_err(
            "turn.credential_keychain_service",
            "must match ^[A-Za-z0-9][A-Za-z0-9._-]*$",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    static CONFIG_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self, io::Error> {
            let seq = CONFIG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "owo-room-cfg-test-{label}-{}-{seq}",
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
    fn valid_v1_toml_parses_with_defaults() -> Result<(), Box<dyn std::error::Error>> {
        let cfg = RoomConfig::parse_toml("schema_version = 1\n")?;
        assert_eq!(cfg, RoomConfig::default());
        Ok(())
    }

    #[test]
    fn rejects_unknown_field_and_plaintext_turn_secret() {
        let unknown = RoomConfig::parse_toml("schema_version = 1\nunexpected_key = true\n");
        assert!(matches!(unknown, Err(ConfigError::Parse(_))));

        let secret = RoomConfig::parse_toml(
            "schema_version = 1\n[turn]\nenabled = true\npassword = \"leak\"\n",
        );
        assert!(matches!(secret, Err(ConfigError::Parse(_))));
    }

    #[test]
    fn rejects_missing_or_wrong_schema_version() {
        assert!(matches!(
            RoomConfig::parse_toml("zero_idle_ports = true\n"),
            Err(ConfigError::Parse(_))
        ));
        assert!(matches!(
            RoomConfig::parse_toml("schema_version = 2\n"),
            Err(ConfigError::Validation {
                field: "schema_version",
                ..
            })
        ));
    }

    #[test]
    fn rejects_hard_invariant_weakening_and_custom_ingress_without_url() {
        assert!(RoomConfig::parse_toml("schema_version = 1\nzero_idle_ports = false\n").is_err());
        assert!(RoomConfig::parse_toml("schema_version = 1\nzero_cloud_relay = false\n").is_err());
        assert!(
            RoomConfig::parse_toml(
                "schema_version = 1\n[session]\nrequire_knocking_room = false\n"
            )
            .is_err()
        );
        assert!(
            RoomConfig::parse_toml(
                "schema_version = 1\n[owo_speak_rec_broadcast]\nrequire_visible_indicator = false\n"
            )
            .is_err()
        );
        assert!(
            RoomConfig::parse_toml(
                "schema_version = 1\n[coworking]\nallow_unapproved_remote_input = true\n"
            )
            .is_err()
        );
        assert!(
            RoomConfig::parse_toml("schema_version = 1\n[ingress]\nmode = \"custom\"\n").is_err()
        );
        assert!(
            RoomConfig::parse_toml(
                "schema_version = 1\n[ingress]\nmode = \"custom\"\npublic_url = \"http://insecure.example\"\n"
            )
            .is_err()
        );
        assert!(
            RoomConfig::parse_toml(
                "schema_version = 1\n[ingress]\nmode = \"custom\"\npublic_url = \"https://room.example.com\"\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_oversized_65kib_file_before_parsing() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("oversized")?;
        let path = dir.path().join("room.toml");
        let mut big = String::from("schema_version = 1\n# ");
        big.push_str(&"x".repeat(65 * 1024));
        fs::write(&path, big)?;

        let err = RoomConfig::load_from_path(&path);
        assert!(matches!(err, Err(ConfigError::TooLarge { .. })));
        Ok(())
    }

    #[test]
    fn rejects_symlinked_config_path() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("symlink")?;
        let real = dir.path().join("real.toml");
        let link = dir.path().join("room.toml");
        fs::write(&real, "schema_version = 1\n")?;
        symlink(&real, &link)?;

        assert!(matches!(
            RoomConfig::load_from_path(&link),
            Err(ConfigError::SymlinkRejected { .. })
        ));
        assert!(matches!(
            write_atomic_0600(&link, &RoomConfig::default()),
            Err(ConfigError::SymlinkRejected { .. })
        ));
        Ok(())
    }

    #[test]
    fn write_atomic_0600_round_trips_replaces_and_leaves_no_temp_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("atomic")?;
        let path = dir.path().join("room.toml");

        let mut cfg = RoomConfig::default();
        cfg.session.max_peers = 8;
        write_atomic_0600(&path, &cfg)?;

        let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(RoomConfig::load_from_path(&path)?, cfg);

        // Replace existing file atomically with updated value.
        cfg.session.max_peers = 12;
        write_atomic_0600(&path, &cfg)?;
        assert_eq!(RoomConfig::load_from_path(&path)?, cfg);

        // Verify no leftover temp files exist in the directory.
        let entries: Vec<String> = fs::read_dir(dir.path())?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["room.toml".to_string()]);
        Ok(())
    }

    #[test]
    fn rejects_fifo_without_blocking() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("fifo")?;
        let fifo_path = dir.path().join("room.toml");
        let c_fifo = path_to_cstring(&fifo_path)?;
        // SAFETY: `c_fifo` is a valid NUL-terminated path for creating a test FIFO.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0);

        let res = RoomConfig::load_from_path(&fifo_path);
        assert!(matches!(res, Err(ConfigError::NotARegularFile { .. })));
        Ok(())
    }
}
