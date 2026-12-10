//! Fail-closed defense-in-depth `mcp-policy.toml` (`services.room`) evaluator and
//! MCP anti-spoofing guard aligned with `owod` and `.owo-spec/schemas/v1/mcp-policy.schema.json`.
//!
//! Security invariants:
//! - Missing, malformed, symlinked (`O_NOFOLLOW`), or group/world-writable (`mode & 0o022 != 0`)
//!   `mcp-policy.toml` files fail closed (deny all non-`AllowSafety` actions).
//! - Unknown actions (not in [`crate::parity::PARITY_TOOLS`]) always deny fail-closed.
//! - Untrusted/MCP callers claiming `actor = "human"` are immediately rejected (`SpoofedHumanActor`).
//! - `AllowSafety` kill-switches (`stop_room`, `kick_peer`, `revoke_terminal_share`) execute
//!   immediately without approval cards, even under restricted policy states.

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
    /// `mcp-policy.toml` is missing (fails closed for non-`AllowSafety` actions).
    #[error("mcp-policy.toml not found at {}", path.display())]
    MissingFile { path: PathBuf },

    /// `mcp-policy.toml` exceeds `MAX_POLICY_FILE_BYTES`.
    #[error("mcp-policy.toml exceeds maximum size ({max} bytes)")]
    FileTooLarge { max: usize },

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
    /// `AllowSafety` kill-switch permitted immediately without approval cards.
    AllowSafety,
    /// `PromptUser` action permitted only with a valid, unused BLAKE3-bound Pillar 5 approval card.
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

    /// Creates an in-memory standard policy (`services.room.mode = "allow"`), where `ReadOnly`
    /// runs directly, `PromptUser` always requires Pillar 5 approval, and `AllowSafety` executes
    /// immediately.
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

        // SAFETY: `dir_fd` is a valid open directory fd and `c_name` is a NUL-terminated C string.
        // `O_NONBLOCK` prevents blocking indefinitely if `path` is a FIFO/named pipe.
        let raw_fd = unsafe {
            libc::openat(
                std::os::fd::AsRawFd::as_raw_fd(&dir_fd),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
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

        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            return Err(PolicyError::InsecurePermissions {
                path: path.to_path_buf(),
                mode,
            });
        }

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

    /// Loads `mcp-policy.toml` from `path`, converting any missing/parse/permission error into a
    /// fail-closed [`RoomPolicy`] so callers can still execute `AllowSafety` kill-switches while
    /// denying all other actions.
    #[must_use]
    pub fn load_or_fail_closed(path: &Path) -> Self {
        match Self::load_from_path(path) {
            Ok(policy) => policy,
            Err(err) => Self::fail_closed(err.to_string()),
        }
    }

    /// Evaluates whether `caller` may execute `action_name` under this policy.
    ///
    /// Enforces:
    /// 1. Anti-spoofing: MCP callers claiming `actor = "human"` always fail with
    ///    [`PolicyError::SpoofedHumanActor`].
    /// 2. Unknown actions (not in `PARITY_TOOLS`) always return `PolicyDecision::Deny`.
    /// 3. `AllowSafety` kill-switches always return `PolicyDecision::AllowSafety`, even under
    ///    restricted or fail-closed policy states.
    /// 4. Missing/corrupt policy denies all non-`AllowSafety` actions fail-closed.
    /// 5. `PromptUser` actions always require Pillar 5 approval (`PolicyDecision::PromptUser`)
    ///    when permitted by policy; `ReadOnly` actions execute directly when permitted.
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

        // Host-only OwO Speak 1-click meeting controls are restricted strictly to the local host
        // control plane (`DirectControlSock` / `OwodControlPlane`); reject MCP/remote callers.
        if matches!(tool.action, "speak_meeting_start" | "speak_meeting_stop")
            && !matches!(
                caller.transport,
                CallerTransport::DirectControlSock | CallerTransport::OwodControlPlane
            )
        {
            return Ok(PolicyDecision::Deny {
                reason: format!(
                    "host-only action '{}': only local host control plane may control OwO Speak recording",
                    tool.action
                ),
            });
        }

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

        if merged_override == Some(ActionPolicyDecision::Deny) {
            return Ok(PolicyDecision::Deny {
                reason: format!(
                    "action '{}' is explicitly denied by mcp-policy.toml",
                    tool.mcp_tool
                ),
            });
        }

        match tool.tier {
            ParityTier::ReadOnly => match (room_mode, merged_override) {
                (ServicePolicyTier::Deny, _) => Ok(PolicyDecision::Deny {
                    reason: "services.room.mode is 'deny' in mcp-policy.toml".to_owned(),
                }),
                (_, Some(ActionPolicyDecision::PromptUser)) => Ok(PolicyDecision::PromptUser),
                (
                    ServicePolicyTier::Allow
                    | ServicePolicyTier::ReadOnly
                    | ServicePolicyTier::PromptUser,
                    _,
                ) => Ok(PolicyDecision::AllowReadOnly),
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
                ServicePolicyTier::Allow | ServicePolicyTier::PromptUser => {
                    // PromptUser actions ALWAYS require a Pillar 5 Micro-Approval Card.
                    Ok(PolicyDecision::PromptUser)
                }
            },
            ParityTier::AllowSafety => Ok(PolicyDecision::AllowSafety),
        }
    }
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
    fn missing_and_corrupt_policy_fail_closed_while_preserving_allow_safety()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_policy_dir("missing")?;
        let missing = dir.join("mcp-policy.toml");
        assert!(matches!(
            RoomPolicy::load_from_path(&missing),
            Err(PolicyError::MissingFile { .. })
        ));

        let policy = RoomPolicy::load_or_fail_closed(&missing);
        let caller = CallerContext::mcp("agent:1", ClaimedActor::Agent);

        // ReadOnly & PromptUser fail closed when policy file is missing.
        assert!(matches!(
            policy.evaluate("status", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.evaluate("start_room", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        // AllowSafety kill-switches still execute immediately!
        for ks in ["stop_room", "kick_peer", "revoke_terminal_share"] {
            assert_eq!(policy.evaluate(ks, &caller)?, PolicyDecision::AllowSafety);
        }

        // Corrupt TOML fails closed.
        let corrupt = dir.join("corrupt.toml");
        fs::write(&corrupt, "not valid = [toml")?;
        fs::set_permissions(&corrupt, fs::Permissions::from_mode(0o600))?;
        assert!(matches!(
            RoomPolicy::load_from_path(&corrupt),
            Err(PolicyError::Parse(_))
        ));

        // Group/world-writable file (mode & 0o022 != 0) fails closed.
        let insecure = dir.join("insecure.toml");
        fs::write(&insecure, "schema_version = 1\n")?;
        fs::set_permissions(&insecure, fs::Permissions::from_mode(0o664))?;
        assert!(matches!(
            RoomPolicy::load_from_path(&insecure),
            Err(PolicyError::InsecurePermissions { .. })
        ));

        // Symlinked policy file fails closed via O_NOFOLLOW.
        let link = dir.join("link-policy.toml");
        std::os::unix::fs::symlink(&corrupt, &link)?;
        assert!(matches!(
            RoomPolicy::load_from_path(&link),
            Err(PolicyError::Path(PathError::SymlinkRejected { .. }))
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

        let legit = CallerContext::mcp("agent:good", ClaimedActor::Agent);
        assert!(matches!(
            policy.evaluate("nonexistent_action", &legit)?,
            PolicyDecision::Deny { .. }
        ));
        Ok(())
    }

    #[test]
    fn allows_read_only_and_allow_safety_and_requires_approval_for_prompt_user()
    -> Result<(), Box<dyn std::error::Error>> {
        let policy = RoomPolicy::parse_toml(
            r#"
schema_version = 1
[services.room]
mode = "allow"
"#,
        )?;
        let caller = CallerContext::mcp("agent:1", ClaimedActor::Agent);

        assert_eq!(
            policy.evaluate("status", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        assert_eq!(
            policy.evaluate("get_recording_state", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        assert_eq!(
            policy.evaluate("list_shared_terminals", &caller)?,
            PolicyDecision::AllowReadOnly
        );
        assert_eq!(
            policy.evaluate("start_room", &caller)?,
            PolicyDecision::PromptUser
        );
        assert_eq!(
            policy.evaluate("admit_peer", &caller)?,
            PolicyDecision::PromptUser
        );
        assert_eq!(
            policy.evaluate("share_terminal", &caller)?,
            PolicyDecision::PromptUser
        );
        assert_eq!(
            policy.evaluate("config_write", &caller)?,
            PolicyDecision::PromptUser
        );
        assert_eq!(
            policy.evaluate("stop_room", &caller)?,
            PolicyDecision::AllowSafety
        );
        assert_eq!(
            policy.evaluate("kick_peer", &caller)?,
            PolicyDecision::AllowSafety
        );
        assert_eq!(
            policy.evaluate("revoke_terminal_share", &caller)?,
            PolicyDecision::AllowSafety
        );

        // Under read-only mode: ReadOnly + AllowSafety succeed, PromptUser denied.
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
        assert!(matches!(
            ro_policy.evaluate("start_room", &caller)?,
            PolicyDecision::Deny { .. }
        ));
        assert_eq!(
            ro_policy.evaluate("stop_room", &caller)?,
            PolicyDecision::AllowSafety
        );
        Ok(())
    }
}
