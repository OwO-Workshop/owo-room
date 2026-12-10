//! Defense-in-depth `mcp-policy.toml` (`services.room`) evaluator and MCP anti-spoofing guard
//! aligned with `owod` and `.owo-spec/schemas/v1/mcp-policy.schema.json`.
//!
//! Security invariants:
//! - Start-Free Default: an absent `mcp-policy.toml` resolves to `ServicePolicyTier::Allow`
//!   (unlocked by default, zero approval prompts). Users opt into `read-only`, `prompt-user`,
//!   or `deny` lockdown in `~/.config/owo/mcp-policy.toml`.
//! - Existing-but-tampered or malformed `mcp-policy.toml` files (corrupt TOML, symlink via
//!   `O_NOFOLLOW`, foreign UID, or group/world-writable `mode & 0o022 != 0`) fail closed
//!   (deny all non-kill-switch actions).
//! - Unknown actions (not in [`crate::parity::PARITY_TOOLS`]) always deny fail-closed.
//! - Untrusted/MCP callers claiming `actor = "human"` are immediately rejected (`SpoofedHumanActor`).
//! - Emergency kill-switches (`stop_room`, `kick_peer`, `revoke_terminal_share`) execute
//!   immediately without approval cards, even under restricted or fail-closed policy states.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};

use owo_room_core::paths::{PathError, open_dir_nofollow};
use serde::Deserialize;
use thiserror::Error;

use crate::parity::{ParityTier, lookup_tool};

/// Maximum permitted `mcp-policy.toml` file size (`64 KiB`).
pub const MAX_POLICY_FILE_BYTES: usize = 64 * 1024;

/// Transport over which a request arrived at `owo-roomd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerTransport {
    /// Direct local `0600` `AF_UNIX` `room/control.sock` peer (authenticated via `getpeereid` + `LOCAL_PEERTOKEN`).
    DirectControlSock,
    /// Control-plane dispatch forwarded by `owod` over `owod.sock`.
    OwodControlPlane,
    /// Untrusted/agent MCP transport (`owo mcp --service room`).
    Mcp,
    /// Remote guest transport (strictly forbidden from invoking host control-plane actions).
    RemoteGuest,
}

/// Actor identity claimed by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimedActor {
    /// Human operator (valid only on trusted local host UI / direct control plane, NEVER over MCP).
    Human,
    /// Autonomous AI agent / MCP client.
    Agent,
    /// No explicit actor claim provided.
    Unspecified,
}

impl ClaimedActor {
    /// Parses an optional `actor` string from request metadata.
    #[must_use]
    pub fn parse_opt(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("human") => Self::Human,
            Some(s) if !s.is_empty() => Self::Agent,
            _ => Self::Unspecified,
        }
    }
}

/// Authenticated caller context evaluated by [`RoomPolicy::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerContext {
    pub transport: CallerTransport,
    pub claimed_actor: ClaimedActor,
    pub caller_id: String,
}

impl CallerContext {
    /// Creates a caller context for a direct local `control.sock` peer.
    #[must_use]
    pub fn direct(caller_id: impl Into<String>, claimed_actor: ClaimedActor) -> Self {
        Self {
            transport: CallerTransport::DirectControlSock,
            claimed_actor,
            caller_id: caller_id.into(),
        }
    }

    /// Creates a caller context for an MCP agent caller.
    #[must_use]
    pub fn mcp(caller_id: impl Into<String>, claimed_actor: ClaimedActor) -> Self {
        Self {
            transport: CallerTransport::Mcp,
            claimed_actor,
            caller_id: caller_id.into(),
        }
    }
}

/// Service-level capability tier in `mcp-policy.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServicePolicyTier {
    Allow,
    ReadOnly,
    PromptUser,
    #[serde(alias = "off")]
    Deny,
}

/// Per-action permission decision in `mcp-policy.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionPolicyDecision {
    Allow,
    PromptUser,
    Deny,
}

impl ActionPolicyDecision {
    /// Merges two decisions with stricter-wins ordering (`deny > prompt-user > allow`).
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::Deny, _) | (_, Self::Deny) => Self::Deny,
            (Self::PromptUser, _) | (_, Self::PromptUser) => Self::PromptUser,
            (Self::Allow, Self::Allow) => Self::Allow,
        }
    }
}

/// Structured fail-closed policy loading and evaluation errors.
#[derive(Debug, Error)]
pub enum PolicyError {
    /// `mcp-policy.toml` is missing (resolves to default-open `Allow` in `load_or_fail_closed`).
    #[error("mcp-policy.toml not found at {}", path.display())]
    MissingFile { path: PathBuf },

    /// `mcp-policy.toml` exceeds `MAX_POLICY_FILE_BYTES`.
    #[error("mcp-policy.toml exceeds maximum size ({max} bytes)")]
    FileTooLarge { max: usize },

    /// `mcp-policy.toml` is owned by a UID other than the current effective UID.
    #[error(
        "foreign owner uid {file_uid} (expected {expected_uid}) on mcp-policy.toml at {}",
        path.display()
    )]
    ForeignOwner {
        path: PathBuf,
        file_uid: u32,
        expected_uid: u32,
    },

    /// `mcp-policy.toml` permissions are group/world-writable (`mode & 0o022 != 0`).
    #[error("insecure mcp-policy.toml permissions {mode:04o} at {}", path.display())]
    InsecurePermissions { path: PathBuf, mode: u32 },

    /// Path or symlink validation failure (`O_NOFOLLOW`).
    #[error(transparent)]
    Path(#[from] PathError),

    /// TOML syntax or schema validation error.
    #[error("invalid mcp-policy.toml: {0}")]
    Parse(String),

    /// Underlying OS I/O error.
    #[error("failed to read mcp-policy.toml at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    /// Untrusted/MCP caller attempted to spoof `actor = "human"`.
    #[error("anti-spoofing: MCP transport caller cannot claim actor = \"human\"")]
    SpoofedHumanActor,
}

/// Authorization outcome returned by [`RoomPolicy::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// `ReadOnly` action permitted directly without approval cards.
    AllowReadOnly,
    /// Mutating or privileged action permitted directly without approval cards under `allow`.
    Allow,
    /// Emergency `AllowSafety` kill-switch permitted immediately without approval cards.
    AllowSafety,
    /// Action gated by a valid, unused BLAKE3-bound Pillar 5 approval card (`prompt-user`).
    PromptUser,
    /// Action denied fail-closed with a structured reason.
    Deny { reason: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpPolicy {
    schema_version: u32,
    #[serde(default)]
    default_action: Option<ServicePolicyTier>,
    #[serde(default)]
    fail_closed_on_invalid: Option<bool>,
    #[serde(default, rename = "immutable_via_mcp")]
    _immutable_via_mcp: Option<bool>,
    #[serde(default)]
    services: BTreeMap<String, toml::Value>,
    #[serde(default)]
    actions: BTreeMap<String, ActionPolicyDecision>,
    #[serde(default, rename = "profiles")]
    _profiles: BTreeMap<String, toml::Value>,
    #[serde(default, rename = "audit")]
    _audit: Option<toml::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServicePolicy {
    #[serde(default)]
    mode: Option<ServicePolicyTier>,
    #[serde(default)]
    actions: BTreeMap<String, ActionPolicyDecision>,
    #[serde(default, rename = "require_touch_id")]
    _require_touch_id: Option<bool>,
    #[serde(default, rename = "deny_pty_descendants")]
    _deny_pty_descendants: Option<bool>,
}

/// Parsed fail-closed defense-in-depth policy state for `services.room`.
#[derive(Debug, Clone)]
pub struct RoomPolicy {
    state: PolicyState,
}

#[derive(Debug, Clone)]
enum PolicyState {
    Loaded {
        room_mode: ServicePolicyTier,
        room_actions: BTreeMap<String, ActionPolicyDecision>,
        top_actions: BTreeMap<String, ActionPolicyDecision>,
    },
    FailClosed {
        reason: String,
    },
}

impl RoomPolicy {
    /// Creates a fail-closed policy that denies all non-`AllowSafety` actions.
    #[must_use]
    pub fn fail_closed(reason: impl Into<String>) -> Self {
        Self {
            state: PolicyState::FailClosed {
                reason: reason.into(),
            },
        }
    }

    /// Creates an in-memory default-open policy (`services.room.mode = "allow"`), where room
    /// actions execute directly without approval prompts.
    #[must_use]
    pub fn standard_loaded() -> Self {
        Self {
            state: PolicyState::Loaded {
                room_mode: ServicePolicyTier::Allow,
                room_actions: BTreeMap::new(),
                top_actions: BTreeMap::new(),
            },
        }
    }

    /// Resolves `~/.config/owo/mcp-policy.toml` (honoring `OWO_CONFIG_DIR` / `OWO_ROOM_HOME`)
    /// and loads it with [`Self::load_or_fail_closed`], defaulting to [`Self::standard_loaded`]
    /// when absent or when `HOME` is unset, and failing closed on invalid path overrides.
    #[must_use]
    pub fn load_effective_default() -> Self {
        match owo_room_core::paths::RoomPaths::from_env() {
            Ok(paths) => Self::load_or_fail_closed(&paths.config_dir().join("mcp-policy.toml")),
            Err(PathError::MissingEnv { .. }) => Self::standard_loaded(),
            Err(err) => Self::fail_closed(err.to_string()),
        }
    }

    /// Returns `true` when `action_name` requires a Pillar 5 Micro-Approval Card under this
    /// effective policy (`false` under default-open `Allow`; `true` when opted into `PromptUser`).
    #[must_use]
    pub fn requires_approval_for_action(&self, action_name: &str) -> bool {
        let probe = CallerContext::mcp("manifest", ClaimedActor::Agent);
        matches!(
            self.evaluate(action_name, &probe),
            Ok(PolicyDecision::PromptUser)
        )
    }

    /// Parses `mcp-policy.toml` content fail-closed.
    pub fn parse_toml(raw: &str) -> Result<Self, PolicyError> {
        let parsed: RawMcpPolicy =
            toml::from_str(raw).map_err(|err| PolicyError::Parse(err.to_string()))?;
        if parsed.schema_version != 1 {
            return Err(PolicyError::Parse(format!(
                "unsupported schema_version {} (expected 1)",
                parsed.schema_version
            )));
        }
        if parsed.fail_closed_on_invalid == Some(false) {
            return Err(PolicyError::Parse(
                "fail_closed_on_invalid must be true".to_owned(),
            ));
        }

        let default_mode = parsed.default_action.unwrap_or(ServicePolicyTier::Allow);
        let (room_mode, room_actions) = match parsed.services.get("room") {
            Some(raw_room) => {
                let svc: RawServicePolicy = raw_room
                    .clone()
                    .try_into()
                    .map_err(|err: toml::de::Error| PolicyError::Parse(err.to_string()))?;
                (svc.mode.unwrap_or(default_mode), svc.actions)
            }
            None => (default_mode, BTreeMap::new()),
        };

        Ok(Self {
            state: PolicyState::Loaded {
                room_mode,
                room_actions,
                top_actions: parsed.actions,
            },
        })
    }

    /// Loads `mcp-policy.toml` from `path` with `O_NOFOLLOW` symlink checks and `mode & 0o022 == 0`
    /// permission enforcement. Returns `Err` on missing, symlinked, insecure, or corrupt files.
    pub fn load_from_path(path: &Path) -> Result<Self, PolicyError> {
        let parent = path.parent().ok_or_else(|| {
            PolicyError::Path(PathError::InvalidPath {
                path: path.display().to_string(),
                reason: "policy path has no parent directory",
            })
        })?;
        let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
            PolicyError::Path(PathError::InvalidPath {
                path: path.display().to_string(),
                reason: "policy path has no valid UTF-8 filename",
            })
        })?;

        let dir_fd = open_dir_nofollow(parent).map_err(|err| match err {
            PathError::Io { ref source, .. } if source.kind() == io::ErrorKind::NotFound => {
                PolicyError::MissingFile {
                    path: path.to_path_buf(),
                }
            }
            other => PolicyError::Path(other),
        })?;
        let c_name = CString::new(file_name).map_err(|_| {
            PolicyError::Path(PathError::InvalidPath {
                path: path.display().to_string(),
                reason: "policy filename contains interior NUL",
            })
        })?;

        // SAFETY: `libc::geteuid()` has no preconditions and returns the current effective UID;
        // `dir_fd` is a valid open directory fd, `c_name` is a NUL-terminated C string, and
        // `O_NONBLOCK` prevents blocking indefinitely if `path` is a FIFO/named pipe. Calling
        // `geteuid()` before `openat()` preserves `errno` for `io::Error::last_os_error()`.
        let (expected_uid, raw_fd) = unsafe {
            (
                libc::geteuid(),
                libc::openat(
                    std::os::fd::AsRawFd::as_raw_fd(&dir_fd),
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                ),
            )
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOENT) => Err(PolicyError::MissingFile {
                    path: path.to_path_buf(),
                }),
                Some(libc::ELOOP) => Err(PolicyError::Path(PathError::SymlinkRejected {
                    path: path.to_path_buf(),
                })),
                _ => Err(PolicyError::Io {
                    path: path.to_path_buf(),
                    source: err,
                }),
            };
        }

        // SAFETY: `raw_fd` was returned by `openat` above and is owned exclusively by this File.
        let file = unsafe { File::from_raw_fd(raw_fd) };
        let meta = file.metadata().map_err(|source| PolicyError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if !meta.is_file() {
            return Err(PolicyError::Parse(format!(
                "mcp-policy.toml at {} is not a regular file",
                path.display()
            )));
        }

        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        validate_file_security(
            path,
            meta.uid(),
            expected_uid,
            meta.permissions().mode() & 0o777,
        )?;

        let mut buf = String::new();
        file.take((MAX_POLICY_FILE_BYTES + 1) as u64)
            .read_to_string(&mut buf)
            .map_err(|source| PolicyError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if buf.len() > MAX_POLICY_FILE_BYTES {
            return Err(PolicyError::FileTooLarge {
                max: MAX_POLICY_FILE_BYTES,
            });
        }

        Self::parse_toml(&buf)
    }

    /// Loads `mcp-policy.toml` from `path`.
    ///
    /// - When `path` is absent (`MissingFile`), returns [`Self::standard_loaded`] (`Allow`,
    ///   unlocked by default).
    /// - When `path` exists but is tampered or malformed (symlink, foreign UID, group/world-
    ///   writable, corrupt TOML, oversized), fails closed while still permitting emergency
    ///   kill-switches (`stop_room`, `kick_peer`, `revoke_terminal_share`).
    #[must_use]
    pub fn load_or_fail_closed(path: &Path) -> Self {
        match Self::load_from_path(path) {
            Ok(policy) => policy,
            Err(PolicyError::MissingFile { .. }) => Self::standard_loaded(),
            Err(err) => Self::fail_closed(err.to_string()),
        }
    }

    /// Evaluates whether `caller` may execute `action_name` under this policy.
    ///
    /// Enforces:
    /// 1. Remote guests are always denied on the host control plane.
    /// 2. Anti-spoofing: MCP callers claiming `actor = "human"` always fail with
    ///    [`PolicyError::SpoofedHumanActor`].
    /// 3. Unknown actions (not in `PARITY_TOOLS`) always return `PolicyDecision::Deny`.
    /// 4. Emergency kill-switches (`stop_room`, `kick_peer`, `revoke_terminal_share`) always
    ///    return `PolicyDecision::AllowSafety`, even under restricted or fail-closed policy states.
    /// 5. Existing-but-tampered/malformed policy denies all non-kill-switch actions fail-closed.
    /// 6. Under `ServicePolicyTier::Allow`, actions execute directly without approval prompts;
    ///    opt-in `PromptUser` / `ReadOnly` / `Deny` and per-action overrides enforce restrictions.
    pub fn evaluate(
        &self,
        action_name: &str,
        caller: &CallerContext,
    ) -> Result<PolicyDecision, PolicyError> {
        if caller.transport == CallerTransport::RemoteGuest {
            return Ok(PolicyDecision::Deny {
                reason: "remote guests are unauthorized to invoke host control-plane actions"
                    .to_owned(),
            });
        }

        if caller.transport == CallerTransport::Mcp && caller.claimed_actor == ClaimedActor::Human {
            return Err(PolicyError::SpoofedHumanActor);
        }

        let Some(tool) = lookup_tool(action_name) else {
            return Ok(PolicyDecision::Deny {
                reason: format!("unknown room action '{action_name}' (fail-closed)"),
            });
        };

        // Emergency kill-switches execute immediately without approval prompts even under
        // restricted or fail-closed policy states.
        if tool.tier == ParityTier::AllowSafety {
            return Ok(PolicyDecision::AllowSafety);
        }

        let (room_mode, room_actions, top_actions) = match &self.state {
            PolicyState::Loaded {
                room_mode,
                room_actions,
                top_actions,
            } => (room_mode, room_actions, top_actions),
            PolicyState::FailClosed { reason } => {
                return Ok(PolicyDecision::Deny {
                    reason: format!("policy fail-closed: {reason}"),
                });
            }
        };

        // Merge per-action overrides (stricter wins: deny > prompt-user > allow).
        let merged_override = match (
            room_actions.get(tool.action).copied(),
            top_actions.get(tool.mcp_tool).copied(),
        ) {
            (Some(a), Some(b)) => Some(a.stricter(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        match merged_override {
            Some(ActionPolicyDecision::Deny) => {
                return Ok(PolicyDecision::Deny {
                    reason: format!(
                        "action '{}' is explicitly denied by mcp-policy.toml",
                        tool.mcp_tool
                    ),
                });
            }
            Some(ActionPolicyDecision::PromptUser) => {
                return Ok(PolicyDecision::PromptUser);
            }
            Some(ActionPolicyDecision::Allow) => {
                return Ok(if tool.tier == ParityTier::ReadOnly {
                    PolicyDecision::AllowReadOnly
                } else {
                    PolicyDecision::Allow
                });
            }
            None => {}
        }

        match tool.tier {
            ParityTier::ReadOnly => match room_mode {
                ServicePolicyTier::Deny => Ok(PolicyDecision::Deny {
                    reason: "services.room.mode is 'deny' in mcp-policy.toml".to_owned(),
                }),
                ServicePolicyTier::Allow
                | ServicePolicyTier::ReadOnly
                | ServicePolicyTier::PromptUser => Ok(PolicyDecision::AllowReadOnly),
            },
            ParityTier::PromptUser => match room_mode {
                ServicePolicyTier::Deny => Ok(PolicyDecision::Deny {
                    reason: "services.room.mode is 'deny' in mcp-policy.toml".to_owned(),
                }),
                ServicePolicyTier::ReadOnly => Ok(PolicyDecision::Deny {
                    reason: format!(
                        "action '{}' is denied under services.room.mode = 'read-only'",
                        tool.mcp_tool
                    ),
                }),
                ServicePolicyTier::Allow => Ok(PolicyDecision::Allow),
                ServicePolicyTier::PromptUser => Ok(PolicyDecision::PromptUser),
            },
            ParityTier::AllowSafety => Ok(PolicyDecision::AllowSafety),
        }
    }
}

fn validate_file_security(
    path: &Path,
    file_uid: u32,
    expected_uid: u32,
    mode: u32,
) -> Result<(), PolicyError> {
    if file_uid != expected_uid {
        return Err(PolicyError::ForeignOwner {
            path: path.to_path_buf(),
            file_uid,
            expected_uid,
        });
    }
    if mode & 0o022 != 0 {
        return Err(PolicyError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static POLICY_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_policy_dir(tag: &str) -> Result<PathBuf, io::Error> {
        let seq = POLICY_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("owo-pol-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        Ok(dir)
    }

    #[test]
    fn missing_policy_defaults_to_allow_while_tampered_or_corrupt_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_policy_dir("missing")?;
        let missing = dir.join("mcp-policy.toml");
        assert!(matches!(
            RoomPolicy::load_from_path(&missing),
            Err(PolicyError::MissingFile { .. })
        ));

        // Absent mcp-policy.toml resolves to standard_loaded() (Allow), executing room actions
        // directly without prompts.
        let policy = RoomPolicy::load_or_fail_closed(&missing);
        let caller = CallerContext::mcp("agent:1", ClaimedActor::Agent);
        assert_eq!(
            policy.evaluate("status", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        for action in [
            "start_room",
            "admit_peer",
            "share_terminal",
            "config_write",
            "speak_meeting_start",
            "speak_meeting_stop",
        ] {
            assert_eq!(policy.evaluate(action, &caller)?, PolicyDecision::Allow);
            assert!(!policy.requires_approval_for_action(action));
        }
        for ks in ["stop_room", "kick_peer", "revoke_terminal_share"] {
            assert_eq!(policy.evaluate(ks, &caller)?, PolicyDecision::AllowSafety);
        }

        // Corrupt TOML fails closed while preserving emergency kill-switches.
        let corrupt = dir.join("corrupt.toml");
        fs::write(&corrupt, "not valid = [toml")?;
        fs::set_permissions(&corrupt, fs::Permissions::from_mode(0o600))?;
        assert!(matches!(
            RoomPolicy::load_from_path(&corrupt),
            Err(PolicyError::Parse(_))
        ));
        let corrupt_policy = RoomPolicy::load_or_fail_closed(&corrupt);
        assert!(matches!(
            corrupt_policy.evaluate("status", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            corrupt_policy.evaluate("start_room", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            corrupt_policy.evaluate("speak_meeting_start", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        for ks in ["stop_room", "kick_peer", "revoke_terminal_share"] {
            assert_eq!(
                corrupt_policy.evaluate(ks, &caller)?,
                PolicyDecision::AllowSafety
            );
        }

        // Group/world-writable file (mode & 0o022 != 0) fails closed.
        let insecure = dir.join("insecure.toml");
        fs::write(&insecure, "schema_version = 1\n")?;
        fs::set_permissions(&insecure, fs::Permissions::from_mode(0o664))?;
        assert!(matches!(
            RoomPolicy::load_from_path(&insecure),
            Err(PolicyError::InsecurePermissions { .. })
        ));
        let insecure_policy = RoomPolicy::load_or_fail_closed(&insecure);
        assert!(matches!(
            insecure_policy.evaluate("start_room", &caller)?,
            PolicyDecision::Deny { .. }
        ));

        // Foreign-UID file fails closed.
        assert!(matches!(
            validate_file_security(&insecure, 9999, 501, 0o600),
            Err(PolicyError::ForeignOwner {
                file_uid: 9999,
                expected_uid: 501,
                ..
            })
        ));

        // Symlinked policy file fails closed via O_NOFOLLOW.
        let link = dir.join("link-policy.toml");
        std::os::unix::fs::symlink(&corrupt, &link)?;
        assert!(matches!(
            RoomPolicy::load_from_path(&link),
            Err(PolicyError::Path(PathError::SymlinkRejected { .. }))
        ));
        let link_policy = RoomPolicy::load_or_fail_closed(&link);
        assert!(matches!(
            link_policy.evaluate("status", &caller)?,
            PolicyDecision::Deny { .. }
        ));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn rejects_spoofed_human_actor_over_mcp_and_unknown_actions()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = RoomPolicy::parse_toml("schema_version = 1\n")?;
        let spoofed = CallerContext::mcp("agent:evil", ClaimedActor::Human);
        assert!(matches!(
            policy.evaluate("status", &spoofed),
            Err(PolicyError::SpoofedHumanActor)
        ));
        assert!(matches!(
            policy.evaluate("stop_room", &spoofed),
            Err(PolicyError::SpoofedHumanActor)
        ));

        let guest = CallerContext {
            transport: CallerTransport::RemoteGuest,
            claimed_actor: ClaimedActor::Unspecified,
            caller_id: "guest:1".to_owned(),
        };
        assert!(matches!(
            policy.evaluate("speak_meeting_start", &guest)?,
            PolicyDecision::Deny { .. }
        ));

        let legit = CallerContext::mcp("agent:good", ClaimedActor::Agent);
        assert!(matches!(
            policy.evaluate("nonexistent_action", &legit)?,
            PolicyDecision::Deny { .. }
        ));
        Ok(())
    }

    #[test]
    fn enforces_unlocked_allow_and_opt_in_prompt_user_read_only_and_deny()
    -> Result<(), Box<dyn std::error::Error>> {
        let caller = CallerContext::mcp("agent:1", ClaimedActor::Agent);

        // 1. Default Allow: ReadOnly + mutating + speak_meeting_* execute directly without prompts.
        let allow_policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "allow"
"#,
        )?;
        assert_eq!(
            allow_policy.evaluate("status", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        for action in [
            "start_room",
            "admit_peer",
            "share_terminal",
            "config_write",
            "speak_meeting_start",
            "speak_meeting_stop",
        ] {
            assert_eq!(
                allow_policy.evaluate(action, &caller)?,
                PolicyDecision::Allow
            );
            assert!(!allow_policy.requires_approval_for_action(action));
        }
        for ks in ["stop_room", "kick_peer", "revoke_terminal_share"] {
            assert_eq!(
                allow_policy.evaluate(ks, &caller)?,
                PolicyDecision::AllowSafety
            );
        }

        // 2. Opt-in PromptUser: ReadOnly + AllowSafety execute directly; mutating + speak_meeting_* gated.
        let prompt_policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "prompt-user"
"#,
        )?;
        assert_eq!(
            prompt_policy.evaluate("status", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        assert!(!prompt_policy.requires_approval_for_action("status"));
        for action in [
            "start_room",
            "admit_peer",
            "share_terminal",
            "config_write",
            "speak_meeting_start",
            "speak_meeting_stop",
        ] {
            assert_eq!(
                prompt_policy.evaluate(action, &caller)?,
                PolicyDecision::PromptUser
            );
            assert!(prompt_policy.requires_approval_for_action(action));
        }
        for ks in ["stop_room", "kick_peer", "revoke_terminal_share"] {
            assert_eq!(
                prompt_policy.evaluate(ks, &caller)?,
                PolicyDecision::AllowSafety
            );
            assert!(!prompt_policy.requires_approval_for_action(ks));
        }

        // 3. Opt-in ReadOnly: ReadOnly + kill-switches succeed; mutating + speak_meeting_* denied.
        let ro_policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "read-only"
"#,
        )?;
        assert_eq!(
            ro_policy.evaluate("status", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        for action in [
            "start_room",
            "admit_peer",
            "share_terminal",
            "config_write",
            "speak_meeting_start",
            "speak_meeting_stop",
        ] {
            assert!(matches!(
                ro_policy.evaluate(action, &caller)?,
                PolicyDecision::Deny { .. }
            ));
        }
        assert_eq!(
            ro_policy.evaluate("stop_room", &caller)?,
            PolicyDecision::AllowSafety
        );

        // 4. Opt-in Deny: ReadOnly + mutating + speak_meeting_* denied; kill-switches still allowed.
        let deny_policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "deny"
"#,
        )?;
        assert!(matches!(
            deny_policy.evaluate("status", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            deny_policy.evaluate("speak_meeting_start", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert_eq!(
            deny_policy.evaluate("stop_room", &caller)?,
            PolicyDecision::AllowSafety
        );

        // 5. Per-action override under Allow: stricter decision wins.
        let override_policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "allow"
[services.room.actions]
start_room = "prompt-user"
config_write = "deny"
"#,
        )?;
        assert_eq!(
            override_policy.evaluate("start_room", &caller)?,
            PolicyDecision::PromptUser
        );
        assert!(override_policy.requires_approval_for_action("start_room"));
        assert!(matches!(
            override_policy.evaluate("config_write", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert_eq!(
            override_policy.evaluate("admit_peer", &caller)?,
            PolicyDecision::Allow
        );
        Ok(())
    }
}
