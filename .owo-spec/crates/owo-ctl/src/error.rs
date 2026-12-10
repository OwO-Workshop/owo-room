//! Canonical `owo-ctl/v1` error codes, wire error objects, and crate error types.

use std::fmt;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::version::UnsupportedVersionData;

/// Canonical stable `owo-ctl/v1` error codes matching `protocols/owo-ctl/v1/schemas/error.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ErrorCode {
    InvalidFrame,
    FrameTooLarge,
    JsonDepthExceeded,
    InvalidUtf8,
    HandshakeRequired,
    UnsupportedVersion,
    MethodNotFound,
    InvalidParams,
    Unauthorized,
    PtyAncestryDenied,
    PolicyDenied,
    ApprovalRequired,
    SecretRejected,
    RateLimited,
    TooManyInflight,
    SlowConsumer,
    Timeout,
    Unavailable,
    Conflict,
    LockedByHuman,
    InternalError,
}

impl ErrorCode {
    /// Returns the canonical wire string representation for this error code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidFrame => "INVALID_FRAME",
            Self::FrameTooLarge => "FRAME_TOO_LARGE",
            Self::JsonDepthExceeded => "JSON_DEPTH_EXCEEDED",
            Self::InvalidUtf8 => "INVALID_UTF8",
            Self::HandshakeRequired => "HANDSHAKE_REQUIRED",
            Self::UnsupportedVersion => "UNSUPPORTED_VERSION",
            Self::MethodNotFound => "METHOD_NOT_FOUND",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::PtyAncestryDenied => "PTY_ANCESTRY_DENIED",
            Self::PolicyDenied => "POLICY_DENIED",
            Self::ApprovalRequired => "APPROVAL_REQUIRED",
            Self::SecretRejected => "SECRET_REJECTED",
            Self::RateLimited => "RATE_LIMITED",
            Self::TooManyInflight => "TOO_MANY_INFLIGHT",
            Self::SlowConsumer => "SLOW_CONSUMER",
            Self::Timeout => "TIMEOUT",
            Self::Unavailable => "UNAVAILABLE",
            Self::Conflict => "CONFLICT",
            Self::LockedByHuman => "LOCKED_BY_HUMAN",
            Self::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire error payload returned in failed (`"ok": false`) `owo-ctl/v1` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorObject {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

impl ErrorObject {
    /// Constructs a non-retryable error object with no approval ID or extra metadata.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
            approval_id: None,
            data: None,
        }
    }

    /// Marks this error as safely retryable after backoff.
    #[must_use]
    pub const fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// Attaches a Pillar 5 Micro-Approval Card ID (`apr_<16..64 hex>`).
    #[must_use]
    pub fn with_approval_id(mut self, approval_id: impl Into<String>) -> Self {
        self.approval_id = Some(approval_id.into());
        self
    }

    /// Attaches optional structured error metadata.
    #[must_use]
    pub fn with_data(mut self, data: Map<String, Value>) -> Self {
        self.data = Some(data);
        self
    }

    /// Validates wire constraints from `error.schema.json`.
    pub fn validate(&self) -> Result<(), CtlError> {
        if self.message.is_empty() || self.message.len() > 1024 {
            return Err(CtlError::InvalidParams(
                "error.message length must be 1..=1024 bytes".into(),
            ));
        }
        if let Some(ref approval_id) = self.approval_id
            && !is_valid_approval_id(approval_id)
        {
            return Err(CtlError::InvalidParams(format!(
                "invalid approval_id format: {approval_id}"
            )));
        }
        Ok(())
    }
}

/// Validates `^apr_[0-9a-f]{16,64}$`.
#[must_use]
pub fn is_valid_approval_id(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("apr_") else {
        return false;
    };
    (16..=64).contains(&hex.len())
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Unified fail-closed error type for `owo-ctl`.
#[derive(Debug)]
#[non_exhaustive]
pub enum CtlError {
    /// Wire framing violation (zero length, truncated frame, trailing CR/LF, malformed JSON).
    InvalidFrame(String),
    /// Frame or event payload exceeded configured byte cap (rejected before allocation).
    FrameTooLarge { len: usize, max: usize },
    /// JSON nesting depth exceeded `MAX_JSON_DEPTH` (64).
    JsonDepthExceeded { max_depth: usize },
    /// Wire payload was not valid UTF-8.
    InvalidUtf8(String),
    /// Peer sent a non-`hello` frame before completing the mandatory handshake.
    HandshakeRequired,
    /// Protocol version negotiation failed.
    UnsupportedVersion(UnsupportedVersionData),
    /// Schema or parameter validation failure.
    InvalidParams(String),
    /// Socket path failed validation (`SUN_LEN`, NUL/control bytes, or `..` traversal).
    InvalidPath { path: String, reason: String },
    /// Refused to follow a symlink at a socket directory or socket file.
    SymlinkRefused(PathBuf),
    /// Socket directory or file has insecure ownership or permission bits.
    InsecurePermissions {
        path: PathBuf,
        mode: u32,
        uid: u32,
        expected_uid: u32,
        reason: String,
    },
    /// Kernel or code-signing peer verification failed.
    PeerAuth(String),
    /// Peer UID did not match `geteuid()`.
    PeerUidMismatch { peer_uid: u32, expected_uid: u32 },
    /// Peer is a PTY descendant blocked from privileged orchestration.
    PtyAncestryDenied(String),
    /// Remote peer returned a protocol error response.
    Remote(ErrorObject),
    /// Operation timed out.
    Timeout(String),
    /// Underlying OS or I/O error.
    Io {
        context: String,
        source: io::Error,
    },
    /// Internal synchronization lock was poisoned.
    LockPoisoned,
}

impl CtlError {
    /// Maps this error to its canonical `owo-ctl/v1` wire `ErrorCode`.
    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::InvalidFrame(_) => ErrorCode::InvalidFrame,
            Self::FrameTooLarge { .. } => ErrorCode::FrameTooLarge,
            Self::JsonDepthExceeded { .. } => ErrorCode::JsonDepthExceeded,
            Self::InvalidUtf8(_) => ErrorCode::InvalidUtf8,
            Self::HandshakeRequired => ErrorCode::HandshakeRequired,
            Self::UnsupportedVersion { .. } => ErrorCode::UnsupportedVersion,
            Self::InvalidParams(_) | Self::InvalidPath { .. } => ErrorCode::InvalidParams,
            Self::SymlinkRefused(_)
            | Self::InsecurePermissions { .. }
            | Self::PeerAuth(_)
            | Self::PeerUidMismatch { .. } => ErrorCode::Unauthorized,
            Self::PtyAncestryDenied(_) => ErrorCode::PtyAncestryDenied,
            Self::Remote(obj) => obj.code,
            Self::Timeout(_) => ErrorCode::Timeout,
            Self::Io { .. } => ErrorCode::Unavailable,
            Self::LockPoisoned => ErrorCode::InternalError,
        }
    }

    /// Converts this error into a wire `ErrorObject`.
    #[must_use]
    pub fn to_error_object(&self) -> ErrorObject {
        if let Self::Remote(obj) = self {
            return obj.clone();
        }
        let retryable = matches!(self, Self::Timeout(_) | Self::Io { .. });
        let mut msg = self.to_string();
        if msg.len() > 1024 {
            let mut end = 1024;
            while end > 0 && !msg.is_char_boundary(end) {
                end -= 1;
            }
            msg.truncate(end);
        }
        let mut obj = ErrorObject::new(self.error_code(), msg).with_retryable(retryable);
        if let Self::UnsupportedVersion(data) = self {
            obj = obj.with_data(data.to_json_map());
        }
        obj
    }

    /// Wraps an `std::io::Error` with context.
    #[must_use]
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

impl fmt::Display for CtlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFrame(msg) => write!(f, "INVALID_FRAME: {msg}"),
            Self::FrameTooLarge { len, max } => {
                write!(f, "FRAME_TOO_LARGE: {len} bytes exceeds {max}-byte cap")
            }
            Self::JsonDepthExceeded { max_depth } => {
                write!(f, "JSON_DEPTH_EXCEEDED: nesting depth exceeded {max_depth}")
            }
            Self::InvalidUtf8(msg) => write!(f, "INVALID_UTF8: {msg}"),
            Self::HandshakeRequired => {
                write!(f, "HANDSHAKE_REQUIRED: hello must be the first frame")
            }
            Self::UnsupportedVersion(data) => write!(
                f,
                "UNSUPPORTED_VERSION: client {} incompatible with server {}..={} (upgrade: {})",
                data.client_version, data.server_min_version, data.server_version, data.upgrade_cmd
            ),
            Self::InvalidParams(msg) => write!(f, "INVALID_PARAMS: {msg}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid socket path '{path}': {reason}")
            }
            Self::SymlinkRefused(path) => {
                write!(f, "refused symlink at '{}'", path.display())
            }
            Self::InsecurePermissions {
                path,
                mode,
                uid,
                expected_uid,
                reason,
            } => write!(
                f,
                "insecure permissions on '{}' (mode={mode:#o}, uid={uid}, expected_uid={expected_uid}): {reason}",
                path.display()
            ),
            Self::PeerAuth(msg) => write!(f, "UNAUTHORIZED: {msg}"),
            Self::PeerUidMismatch {
                peer_uid,
                expected_uid,
            } => write!(
                f,
                "UNAUTHORIZED: peer euid {peer_uid} does not match expected euid {expected_uid}"
            ),
            Self::PtyAncestryDenied(msg) => write!(f, "PTY_ANCESTRY_DENIED: {msg}"),
            Self::Remote(obj) => write!(f, "{}: {}", obj.code, obj.message),
            Self::Timeout(msg) => write!(f, "TIMEOUT: {msg}"),
            Self::Io { context, source } => write!(f, "I/O error ({context}): {source}"),
            Self::LockPoisoned => write!(f, "INTERNAL_ERROR: internal lock poisoned"),
        }
    }
}

impl std::error::Error for CtlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
