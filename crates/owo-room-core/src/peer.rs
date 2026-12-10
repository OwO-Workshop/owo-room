//! Peer identifiers, explicit peer admission state machine, sanitized display names,
//! room/lobby capacity invariants, and `Zeroizing` host-seat / session tokens.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::token::REDACTED;

/// Maximum admitted peers in a room session (inclusive of the host: 1 host + up to 4 guests).
pub const MAX_PEERS: usize = 5;

/// Maximum concurrent knocking peers waiting in the lobby queue.
pub const MAX_LOBBY_WAITERS: usize = 16;

/// Raw byte length of an opaque server-assigned [`PeerId`] (128 bits).
pub const PEER_ID_BYTES: usize = 16;

/// Prefix for canonical string representation of [`PeerId`] (`peer_<32 lowercase hex>`).
pub const PEER_ID_PREFIX: &str = "peer_";

/// Raw byte length of a 256-bit [`HostSeatToken`] or [`SessionToken`].
pub const PEER_TOKEN_BYTES: usize = 32;

/// Maximum sanitized [`DisplayName`] length in Unicode scalar values.
pub const MAX_DISPLAY_NAME_CHARS: usize = 64;

/// Maximum raw input byte length accepted by [`DisplayName::parse`] before sanitization.
pub const MAX_DISPLAY_NAME_RAW_BYTES: usize = 512;

/// Maximum sanitized `User-Agent` length in Unicode scalar values for Pillar 5 card metadata.
pub const MAX_USER_AGENT_CHARS: usize = 256;

/// Typed fail-closed errors for peer identity, display names, state transitions, and tokens.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PeerError {
    /// OS CSPRNG failed to produce random bytes.
    #[error("OS CSPRNG error: {0}")]
    RandomSource(String),

    /// `PeerId` string did not match `peer_<32 lowercase hex>`.
    #[error("invalid peer_id format")]
    InvalidPeerId,

    /// Invalid peer state machine transition.
    #[error("invalid peer state transition: {from} -> {to}")]
    InvalidTransition { from: PeerState, to: PeerState },

    /// Display name was empty or whitespace-only after stripping control/bidi characters.
    #[error("display name must not be empty")]
    EmptyDisplayName,

    /// Display name exceeded [`MAX_DISPLAY_NAME_CHARS`] (or raw byte cap).
    #[error("display name length ({actual}) exceeds maximum ({max})")]
    DisplayNameTooLong { actual: usize, max: usize },

    /// Admitted peer capacity reached (`max_peers` / [`MAX_PEERS`]).
    #[error("room is full ({current}/{limit} admitted peers)")]
    RoomFull { current: usize, limit: usize },

    /// Lobby waiter queue capacity reached ([`MAX_LOBBY_WAITERS`]).
    #[error("lobby is full ({current}/{limit} waiting peers)")]
    LobbyFull { current: usize, limit: usize },

    /// Base64url decoding failed for a host-seat or session token.
    #[error("invalid token encoding")]
    InvalidTokenEncoding,

    /// Decoded token byte length did not match [`PEER_TOKEN_BYTES`].
    #[error("invalid token length: expected {expected}, got {actual}")]
    InvalidTokenLength { expected: usize, actual: usize },
}

/// Opaque server-assigned 128-bit peer identifier formatted as `peer_<32 lowercase hex>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId([u8; PEER_ID_BYTES]);

impl PeerId {
    /// Generates a fresh 128-bit `PeerId` from the OS CSPRNG.
    pub fn generate() -> Result<Self, PeerError> {
        let mut bytes = [0u8; PEER_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| PeerError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Wraps raw 128-bit bytes into a `PeerId`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; PEER_ID_BYTES]) -> Self {
        Self(bytes)
    }

    /// Returns the raw 128-bit identifier bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; PEER_ID_BYTES] {
        &self.0
    }

    /// Encodes this `PeerId` as `peer_<32 lowercase hex>`.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(PEER_ID_PREFIX.len() + PEER_ID_BYTES * 2);
        out.push_str(PEER_ID_PREFIX);
        for b in self.0 {
            out.push(hex_nibble(b >> 4));
            out.push(hex_nibble(b & 0x0f));
        }
        out
    }

    /// Parses a `PeerId` strictly from `peer_<32 lowercase hex>`.
    pub fn parse(encoded: &str) -> Result<Self, PeerError> {
        let Some(hex) = encoded.strip_prefix(PEER_ID_PREFIX) else {
            return Err(PeerError::InvalidPeerId);
        };
        if hex.len() != PEER_ID_BYTES * 2 {
            return Err(PeerError::InvalidPeerId);
        }
        let mut bytes = [0u8; PEER_ID_BYTES];
        let raw = hex.as_bytes();
        for (idx, slot) in bytes.iter_mut().enumerate() {
            let hi = decode_lower_hex_nibble(raw[idx * 2]).ok_or(PeerError::InvalidPeerId)?;
            let lo = decode_lower_hex_nibble(raw[idx * 2 + 1]).ok_or(PeerError::InvalidPeerId)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PeerId").field(&self.encode()).finish()
    }
}

impl Serialize for PeerId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for PeerId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Role of a participant in an OwO Room session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerRole {
    /// Local host browser tab joining directly via ephemeral [`HostSeatToken`].
    Host,
    /// Remote guest entering via the mandatory knocking-room lobby.
    Guest,
}

/// Explicit admission and connection lifecycle state for a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerState {
    /// Validated `Knock` waiting in the lobby for explicit Pillar 5 host approval.
    Knocking,
    /// Explicitly admitted (or direct host seat) and eligible for WebRTC signaling relay.
    Admitted,
    /// Denied admission or forcibly evicted by `kick_peer` (terminal).
    Kicked,
    /// Disconnected cleanly or via transport/heartbeat drop (terminal).
    Disconnected,
}

impl fmt::Display for PeerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Knocking => f.write_str("knocking"),
            Self::Admitted => f.write_str("admitted"),
            Self::Kicked => f.write_str("kicked"),
            Self::Disconnected => f.write_str("disconnected"),
        }
    }
}

/// Validates whether a peer state transition `from -> to` is permitted.
///
/// `Kicked` and `Disconnected` are strictly terminal states.
pub const fn validate_peer_transition(from: PeerState, to: PeerState) -> Result<(), PeerError> {
    match (from, to) {
        (PeerState::Knocking, PeerState::Admitted)
        | (PeerState::Knocking, PeerState::Kicked)
        | (PeerState::Knocking, PeerState::Disconnected)
        | (PeerState::Admitted, PeerState::Kicked)
        | (PeerState::Admitted, PeerState::Disconnected) => Ok(()),
        _ => Err(PeerError::InvalidTransition { from, to }),
    }
}

/// Checks whether admitting another peer stays within `effective_limit = max_peers.min(MAX_PEERS)`.
pub const fn check_admitted_capacity(
    current_admitted: usize,
    max_peers: usize,
) -> Result<(), PeerError> {
    let limit = if max_peers < MAX_PEERS {
        max_peers
    } else {
        MAX_PEERS
    };
    if current_admitted >= limit {
        return Err(PeerError::RoomFull {
            current: current_admitted,
            limit,
        });
    }
    Ok(())
}

/// Checks whether adding another knocking waiter stays within [`MAX_LOBBY_WAITERS`].
pub const fn check_lobby_capacity(current_waiters: usize) -> Result<(), PeerError> {
    if current_waiters >= MAX_LOBBY_WAITERS {
        return Err(PeerError::LobbyFull {
            current: current_waiters,
            limit: MAX_LOBBY_WAITERS,
        });
    }
    Ok(())
}

/// Returns `true` if `c` is a Unicode control, bidi override/isolate/mark, or zero-width
/// format character that must be stripped from untrusted display names and `User-Agent` strings.
#[must_use]
pub const fn is_disallowed_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// Validated, sanitized peer display name with all ASCII/Unicode control, zero-width,
/// and bidi override characters stripped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct DisplayName(String);

impl DisplayName {
    /// Parses and sanitizes an untrusted display name fail-closed.
    ///
    /// Strips ASCII/Unicode control characters and bidi override/isolate/zero-width characters,
    /// trims outer whitespace, rejects empty results, and caps length at [`MAX_DISPLAY_NAME_CHARS`].
    pub fn parse(raw: &str) -> Result<Self, PeerError> {
        if raw.len() > MAX_DISPLAY_NAME_RAW_BYTES {
            return Err(PeerError::DisplayNameTooLong {
                actual: raw.len(),
                max: MAX_DISPLAY_NAME_RAW_BYTES,
            });
        }
        let cleaned: String = raw
            .chars()
            .filter(|&c| !is_disallowed_display_char(c))
            .collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return Err(PeerError::EmptyDisplayName);
        }
        let char_count = trimmed.chars().count();
        if char_count > MAX_DISPLAY_NAME_CHARS {
            return Err(PeerError::DisplayNameTooLong {
                actual: char_count,
                max: MAX_DISPLAY_NAME_CHARS,
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the sanitized display name as `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for DisplayName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Sanitizes an untrusted HTTP `User-Agent` header for Pillar 5 approval card metadata.
///
/// Strips control characters, bidi overrides, and zero-width characters, trims outer
/// whitespace, caps at [`MAX_USER_AGENT_CHARS`], and returns `"unknown"` if empty.
#[must_use]
pub fn sanitize_user_agent(raw: Option<&str>) -> String {
    let Some(value) = raw else {
        return "unknown".to_owned();
    };
    let cleaned: String = value
        .chars()
        .filter(|&c| !is_disallowed_display_char(c))
        .take(MAX_USER_AGENT_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "unknown".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Ephemeral 256-bit host-seat token allowing the Host Browser Tab to authenticate and join
/// directly as the host seat without knocking for its own Pillar 5 approval card.
///
/// Wrapped in [`Zeroizing`] and redacted in both `Debug` and `Display`.
#[derive(Clone)]
pub struct HostSeatToken(Zeroizing<[u8; PEER_TOKEN_BYTES]>);

impl HostSeatToken {
    /// Generates a fresh 256-bit `HostSeatToken` from the OS CSPRNG.
    pub fn generate() -> Result<Self, PeerError> {
        let mut bytes = Zeroizing::new([0u8; PEER_TOKEN_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(|e| PeerError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Wraps raw 256-bit bytes into a `Zeroizing` `HostSeatToken`.
    #[must_use]
    pub fn from_bytes(bytes: [u8; PEER_TOKEN_BYTES]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Encodes this token as unpadded URL-safe base64 inside a `Zeroizing<String>`.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(self.0.as_ref()))
    }

    /// Parses a 256-bit `HostSeatToken` from unpadded URL-safe base64.
    pub fn parse(encoded: &str) -> Result<Self, PeerError> {
        decode_token_256(encoded).map(Self)
    }

    /// Constant-time equality verification against another `HostSeatToken`.
    #[must_use]
    pub fn verify(&self, candidate: &Self) -> bool {
        bool::from(self.ct_eq(candidate))
    }
}

impl ConstantTimeEq for HostSeatToken {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.as_ref().ct_eq(other.0.as_ref())
    }
}

impl PartialEq for HostSeatToken {
    fn eq(&self, other: &Self) -> bool {
        self.verify(other)
    }
}

impl Eq for HostSeatToken {}

impl fmt::Debug for HostSeatToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for HostSeatToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Scoped 256-bit session token issued to an [`PeerState::Admitted`] peer and revoked
/// immediately on `kick_peer`.
///
/// Wrapped in [`Zeroizing`] and redacted in both `Debug` and `Display`.
#[derive(Clone)]
pub struct SessionToken(Zeroizing<[u8; PEER_TOKEN_BYTES]>);

impl SessionToken {
    /// Generates a fresh 256-bit `SessionToken` from the OS CSPRNG.
    pub fn generate() -> Result<Self, PeerError> {
        let mut bytes = Zeroizing::new([0u8; PEER_TOKEN_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(|e| PeerError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Wraps raw 256-bit bytes into a `Zeroizing` `SessionToken`.
    #[must_use]
    pub fn from_bytes(bytes: [u8; PEER_TOKEN_BYTES]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Encodes this token as unpadded URL-safe base64 inside a `Zeroizing<String>`.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(self.0.as_ref()))
    }

    /// Parses a 256-bit `SessionToken` from unpadded URL-safe base64.
    pub fn parse(encoded: &str) -> Result<Self, PeerError> {
        decode_token_256(encoded).map(Self)
    }

    /// Constant-time verification against another `SessionToken`.
    #[must_use]
    pub fn verify(&self, candidate: &Self) -> bool {
        bool::from(self.ct_eq(candidate))
    }

    /// Returns a domain-separated BLAKE3 digest suitable for revocation lists without
    /// retaining raw secret bytes.
    #[must_use]
    pub fn revocation_digest(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"owo-room.session-token.v1\0");
        hasher.update(self.0.as_ref());
        *hasher.finalize().as_bytes()
    }
}

impl ConstantTimeEq for SessionToken {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.as_ref().ct_eq(other.0.as_ref())
    }
}

impl PartialEq for SessionToken {
    fn eq(&self, other: &Self) -> bool {
        self.verify(other)
    }
}

impl Eq for SessionToken {}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

fn decode_token_256(encoded: &str) -> Result<Zeroizing<[u8; PEER_TOKEN_BYTES]>, PeerError> {
    if encoded.is_empty() || encoded.len() > 128 {
        return Err(PeerError::InvalidTokenLength {
            expected: PEER_TOKEN_BYTES,
            actual: encoded.len(),
        });
    }
    let decoded = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| PeerError::InvalidTokenEncoding)?,
    );
    if decoded.len() != PEER_TOKEN_BYTES {
        return Err(PeerError::InvalidTokenLength {
            expected: PEER_TOKEN_BYTES,
            actual: decoded.len(),
        });
    }
    let mut bytes = Zeroizing::new([0u8; PEER_TOKEN_BYTES]);
    bytes.copy_from_slice(decoded.as_slice());
    Ok(bytes)
}

pub(crate) const fn hex_nibble(n: u8) -> char {
    match n & 0x0f {
        0 => '0',
        1 => '1',
        2 => '2',
        3 => '3',
        4 => '4',
        5 => '5',
        6 => '6',
        7 => '7',
        8 => '8',
        9 => '9',
        10 => 'a',
        11 => 'b',
        12 => 'c',
        13 => 'd',
        14 => 'e',
        _ => 'f',
    }
}

pub(crate) const fn decode_lower_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_generation_roundtrip_and_strict_parsing() -> Result<(), PeerError> {
        let p1 = PeerId::generate()?;
        let p2 = PeerId::generate()?;
        assert_ne!(p1, p2);

        let encoded = p1.encode();
        assert!(encoded.starts_with(PEER_ID_PREFIX));
        assert_eq!(encoded.len(), PEER_ID_PREFIX.len() + 32);
        assert_eq!(PeerId::parse(&encoded)?, p1);

        // Reject uppercase, wrong prefix, wrong length, and non-hex chars
        assert_eq!(
            PeerId::parse(&encoded.to_uppercase()),
            Err(PeerError::InvalidPeerId)
        );
        assert_eq!(
            PeerId::parse("apr_0123456789abcdef0123456789abcdef"),
            Err(PeerError::InvalidPeerId)
        );
        assert_eq!(PeerId::parse("peer_0123"), Err(PeerError::InvalidPeerId));
        assert_eq!(
            PeerId::parse("peer_zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            Err(PeerError::InvalidPeerId)
        );
        Ok(())
    }

    #[test]
    fn peer_state_transition_matrix_enforces_terminal_states() {
        let states = [
            PeerState::Knocking,
            PeerState::Admitted,
            PeerState::Kicked,
            PeerState::Disconnected,
        ];
        for from in states {
            for to in states {
                let expected_ok = matches!(
                    (from, to),
                    (PeerState::Knocking, PeerState::Admitted)
                        | (PeerState::Knocking, PeerState::Kicked)
                        | (PeerState::Knocking, PeerState::Disconnected)
                        | (PeerState::Admitted, PeerState::Kicked)
                        | (PeerState::Admitted, PeerState::Disconnected)
                );
                assert_eq!(
                    validate_peer_transition(from, to).is_ok(),
                    expected_ok,
                    "transition {from} -> {to} expected ok={expected_ok}"
                );
            }
        }
    }

    #[test]
    fn capacity_boundaries_enforce_max_peers_5_and_max_lobby_16() {
        assert_eq!(MAX_PEERS, 5);
        assert_eq!(MAX_LOBBY_WAITERS, 16);

        // Admitted peer cap (1 host + 4 guests = 5)
        for current in 0..5 {
            assert!(check_admitted_capacity(current, MAX_PEERS).is_ok());
        }
        assert_eq!(
            check_admitted_capacity(5, MAX_PEERS),
            Err(PeerError::RoomFull {
                current: 5,
                limit: 5
            })
        );
        // Even if caller passes a higher max_peers, hard cap MAX_PEERS = 5 wins
        assert_eq!(
            check_admitted_capacity(5, 16),
            Err(PeerError::RoomFull {
                current: 5,
                limit: 5
            })
        );
        // Lower configured max_peers is respected
        assert_eq!(
            check_admitted_capacity(3, 3),
            Err(PeerError::RoomFull {
                current: 3,
                limit: 3
            })
        );

        // Lobby cap (16 waiters; 17th rejected)
        for current in 0..16 {
            assert!(check_lobby_capacity(current).is_ok());
        }
        assert_eq!(
            check_lobby_capacity(16),
            Err(PeerError::LobbyFull {
                current: 16,
                limit: 16
            })
        );
    }

    #[test]
    fn display_name_strips_control_zero_width_and_bidi_overrides() -> Result<(), PeerError> {
        let name = DisplayName::parse(
            "  Alice\u{202E}Bob\u{202C}\u{2066}!\u{2069}\u{200E}\u{200F}\u{061C}\u{200B}\u{FEFF}\x00\x07\r\n  ",
        )?;
        assert_eq!(name.as_str(), "AliceBob!");

        // Only control / bidi / whitespace -> rejected
        for empty in [
            "",
            "   \t\r\n  ",
            "\u{202E}\u{202D}\u{2066}\u{2069}\u{200E}\u{200F}\u{061C}",
            "\u{200B}\u{200C}\u{200D}\u{FEFF}\x1b[31m",
        ] {
            // Note: "\x1b[31m" leaves "[31m" which is visible ASCII, so test pure control separately.
            if !empty.contains('[') {
                assert_eq!(DisplayName::parse(empty), Err(PeerError::EmptyDisplayName));
            }
        }

        // Exact max length succeeds; +1 rejected
        let exact_max = "a".repeat(MAX_DISPLAY_NAME_CHARS);
        assert_eq!(DisplayName::parse(&exact_max)?.as_str(), exact_max);

        let too_long = "a".repeat(MAX_DISPLAY_NAME_CHARS + 1);
        assert_eq!(
            DisplayName::parse(&too_long),
            Err(PeerError::DisplayNameTooLong {
                actual: MAX_DISPLAY_NAME_CHARS + 1,
                max: MAX_DISPLAY_NAME_CHARS,
            })
        );

        let raw_too_long = "a".repeat(MAX_DISPLAY_NAME_RAW_BYTES + 1);
        assert!(matches!(
            DisplayName::parse(&raw_too_long),
            Err(PeerError::DisplayNameTooLong { .. })
        ));
        Ok(())
    }

    #[test]
    fn host_seat_and_session_tokens_redact_and_verify_constant_time() -> Result<(), PeerError> {
        let host_a = HostSeatToken::generate()?;
        let host_b = HostSeatToken::generate()?;
        assert!(host_a.verify(&host_a));
        assert!(!host_a.verify(&host_b));

        let encoded = host_a.encode();
        assert_eq!(format!("{host_a:?}"), REDACTED);
        assert_eq!(format!("{host_a}"), REDACTED);
        assert!(!format!("{host_a:?}").contains(encoded.as_str()));

        let parsed = HostSeatToken::parse(encoded.as_str())?;
        assert!(host_a.verify(&parsed));
        assert!(HostSeatToken::parse("not-valid").is_err());

        let sess_a = SessionToken::generate()?;
        let sess_b = SessionToken::generate()?;
        assert!(sess_a.verify(&sess_a));
        assert!(!sess_a.verify(&sess_b));
        assert_ne!(sess_a.revocation_digest(), sess_b.revocation_digest());
        assert_eq!(format!("{sess_a:?}"), REDACTED);
        assert_eq!(format!("{sess_a}"), REDACTED);
        let parsed_sess = SessionToken::parse(sess_a.encode().as_str())?;
        assert!(sess_a.verify(&parsed_sess));
        Ok(())
    }

    #[test]
    fn sanitize_user_agent_strips_hostile_chars_and_bounds_length() {
        assert_eq!(sanitize_user_agent(None), "unknown");
        assert_eq!(sanitize_user_agent(Some("   \r\n\u{202E}  ")), "unknown");
        let hostile = "Mozilla/5.0\r\nX-Injected: evil\u{202E}\u{2066}\x00";
        let sanitized = sanitize_user_agent(Some(hostile));
        assert!(!sanitized.contains('\r'));
        assert!(!sanitized.contains('\n'));
        assert!(!sanitized.contains('\0'));
        assert!(!sanitized.contains('\u{202E}'));
        assert!(sanitized.starts_with("Mozilla/5.0"));

        let huge = "X".repeat(MAX_USER_AGENT_CHARS + 50);
        assert_eq!(
            sanitize_user_agent(Some(&huge)).chars().count(),
            MAX_USER_AGENT_CHARS
        );
    }
}
