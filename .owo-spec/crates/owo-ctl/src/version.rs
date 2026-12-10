//! Zero-dependency SemVer 2.0.0 protocol versioning, negotiation, and fleet compatibility matrix.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Canonical upgrade command returned in `UNSUPPORTED_VERSION` `error.data.upgrade_cmd`.
pub const DEFAULT_UPGRADE_CMD: &str = "owo update";

/// Wire sentinel version string assigned to peers bridged via `allow_legacy_v1 = true`.
pub const LEGACY_V1_VERSION_STR: &str = "1.0.0-legacy";

/// Strict SemVer 2.0.0 `MAJOR.MINOR.PATCH` protocol version (no leading zeros, no pre-release).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl ProtocolVersion {
    /// Creates a new `ProtocolVersion` from numeric components.
    #[must_use]
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses a strict `MAJOR.MINOR.PATCH` string (`^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$`).
    pub fn parse(input: &str) -> Result<Self, ProtocolVersionParseError> {
        if input.is_empty() || input.len() > 32 {
            return Err(ProtocolVersionParseError::InvalidFormat);
        }
        let mut parts = input.split('.');
        let major_s = parts.next().ok_or(ProtocolVersionParseError::InvalidFormat)?;
        let minor_s = parts.next().ok_or(ProtocolVersionParseError::InvalidFormat)?;
        let patch_s = parts.next().ok_or(ProtocolVersionParseError::InvalidFormat)?;
        if parts.next().is_some() {
            return Err(ProtocolVersionParseError::InvalidFormat);
        }
        Ok(Self {
            major: parse_component(major_s)?,
            minor: parse_component(minor_s)?,
            patch: parse_component(patch_s)?,
        })
    }
}

fn parse_component(s: &str) -> Result<u16, ProtocolVersionParseError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProtocolVersionParseError::InvalidFormat);
    }
    if s.len() > 1 && s.starts_with('0') {
        return Err(ProtocolVersionParseError::LeadingZero);
    }
    s.parse::<u16>()
        .map_err(|_| ProtocolVersionParseError::Overflow)
}

/// Error returned when parsing a [`ProtocolVersion`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProtocolVersionParseError {
    /// Input was empty, too long, contained non-digits, pre-release suffix, or wrong dot count.
    InvalidFormat,
    /// A numeric component had a forbidden leading zero (e.g. `01.0.0`).
    LeadingZero,
    /// A numeric component exceeded `u16::MAX`.
    Overflow,
}

impl fmt::Display for ProtocolVersionParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => {
                f.write_str("expected strict SemVer MAJOR.MINOR.PATCH with ASCII digits")
            }
            Self::LeadingZero => f.write_str("leading zeros are forbidden in SemVer components"),
            Self::Overflow => f.write_str("SemVer component exceeds u16::MAX"),
        }
    }
}

impl std::error::Error for ProtocolVersionParseError {}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for ProtocolVersion {
    type Err = ProtocolVersionParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for ProtocolVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ProtocolVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Fleet protocol compatibility verdict (`hello.schema.json#/$defs/protocolCompat`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProtocolCompat {
    /// Peer and daemon share the same `MAJOR.MINOR`.
    Current,
    /// Same `MAJOR`, peer `MINOR` is behind daemon `MINOR` (within `min_protocol_version`).
    MinorBehind,
    /// Same `MAJOR`, peer `MINOR` is ahead of daemon `MINOR` (within `min_protocol_version`).
    MinorAhead,
    /// Peer connected through the 1-release `allow_legacy_v1` integer `1` bridge.
    LegacyV1,
    /// `MAJOR` mismatch or below `min_protocol_version`.
    Incompatible,
    /// Protocol version unavailable (e.g. offline manifest or legacy socket without version).
    #[default]
    Unknown,
}

impl ProtocolCompat {
    /// Canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::MinorBehind => "minor_behind",
            Self::MinorAhead => "minor_ahead",
            Self::LegacyV1 => "legacy_v1",
            Self::Incompatible => "incompatible",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ProtocolCompat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Transport path by which a service is reachable (`hello.schema.json#/$defs/protocolTransport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProtocolTransport {
    Owod,
    LegacyControlSock,
    Offline,
}

/// Structured `error.data` payload attached to `UNSUPPORTED_VERSION` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsupportedVersionData {
    pub server_version: String,
    pub server_min_version: String,
    pub client_version: String,
    pub upgrade_cmd: String,
}

impl UnsupportedVersionData {
    /// Constructs structured metadata for a failed version negotiation.
    #[must_use]
    pub fn new(
        server_version: impl Into<String>,
        server_min_version: impl Into<String>,
        client_version: impl Into<String>,
    ) -> Self {
        Self {
            server_version: server_version.into(),
            server_min_version: server_min_version.into(),
            client_version: client_version.into(),
            upgrade_cmd: DEFAULT_UPGRADE_CMD.to_owned(),
        }
    }

    /// Converts this payload into a JSON object suitable for `ErrorObject::with_data`.
    #[must_use]
    pub(crate) fn to_json_map(&self) -> Map<String, Value> {
        Map::from_iter([
            (
                "server_version".to_owned(),
                Value::String(self.server_version.clone()),
            ),
            (
                "server_min_version".to_owned(),
                Value::String(self.server_min_version.clone()),
            ),
            (
                "client_version".to_owned(),
                Value::String(self.client_version.clone()),
            ),
            (
                "upgrade_cmd".to_owned(),
                Value::String(self.upgrade_cmd.clone()),
            ),
        ])
    }
}

/// Negotiates a SemVer 2.0.0 protocol version between a client and server.
///
/// Fails closed with [`UnsupportedVersionData`] on `MAJOR` mismatch, inverted ranges, or when
/// `min(client, server) < max(client_min, server_min)`.
pub fn negotiate(
    client: ProtocolVersion,
    client_min: ProtocolVersion,
    server: ProtocolVersion,
    server_min: ProtocolVersion,
) -> Result<(ProtocolVersion, ProtocolCompat), UnsupportedVersionData> {
    if client_min > client || server_min > server || client.major != server.major {
        return Err(UnsupportedVersionData::new(
            server.to_string(),
            server_min.to_string(),
            client.to_string(),
        ));
    }
    let negotiated = client.min(server);
    let floor = client_min.max(server_min);
    if negotiated < floor {
        return Err(UnsupportedVersionData::new(
            server.to_string(),
            server_min.to_string(),
            client.to_string(),
        ));
    }
    let compat = match client.minor.cmp(&server.minor) {
        std::cmp::Ordering::Equal => ProtocolCompat::Current,
        std::cmp::Ordering::Less => ProtocolCompat::MinorBehind,
        std::cmp::Ordering::Greater => ProtocolCompat::MinorAhead,
    };
    Ok((negotiated, compat))
}

/// Classifies a peer or offline component manifest version against the running daemon.
///
/// Used by `owod`, `owo doctor`, and `owo status` to emit deterministic `protocol_compat`
/// verdicts for both live sessions and offline manifests.
#[must_use]
pub fn classify_compat(
    peer_version: Option<&str>,
    server: ProtocolVersion,
    server_min: ProtocolVersion,
) -> ProtocolCompat {
    let Some(raw) = peer_version else {
        return ProtocolCompat::Unknown;
    };
    if raw == LEGACY_V1_VERSION_STR {
        return ProtocolCompat::LegacyV1;
    }
    let Ok(peer) = ProtocolVersion::parse(raw) else {
        return ProtocolCompat::Incompatible;
    };
    if server_min > server || peer.major != server.major || peer < server_min {
        return ProtocolCompat::Incompatible;
    }
    match peer.minor.cmp(&server.minor) {
        std::cmp::Ordering::Equal => ProtocolCompat::Current,
        std::cmp::Ordering::Less => ProtocolCompat::MinorBehind,
        std::cmp::Ordering::Greater => ProtocolCompat::MinorAhead,
    }
}

/// Returns `true` if `value` is a strict SemVer `MAJOR.MINOR.PATCH` string or `"1.0.0-legacy"`.
#[must_use]
pub fn is_valid_semver_or_legacy(value: &str) -> bool {
    value == LEGACY_V1_VERSION_STR || ProtocolVersion::parse(value).is_ok()
}
