//! Cryptographic room identifiers, 256-bit capability tokens, and fragment-only
//! universal invite URL encoding/decoding (`https://owoworkshop.dev/room/<id>#<base64url>`).

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Canonical universal join-link base URL prefix (trailing slash included for exact matching).
pub const INVITE_URL_PREFIX: &str = "https://owoworkshop.dev/room/";

/// Exact raw byte length of a 128-bit [`RoomId`].
pub const ROOM_ID_BYTES: usize = 16;

/// Exact raw byte length of a 256-bit [`CapabilityToken`].
pub const CAPABILITY_TOKEN_BYTES: usize = 32;

/// Maximum accepted `#fragment` length in bytes before decoding (DoS guardrail).
pub const MAX_FRAGMENT_BYTES: usize = 4096;

/// Maximum accepted host origin length in bytes.
pub const MAX_ORIGIN_BYTES: usize = 512;

/// Redaction placeholder used by `Debug` and `Display` on secret types.
pub const REDACTED: &str = "[REDACTED]";

/// Typed fail-closed errors for token generation and invite URL / `#fragment` parsing.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TokenError {
    /// OS CSPRNG failed to produce random bytes.
    #[error("OS CSPRNG error: {0}")]
    RandomSource(String),

    /// Base64url decoding failed (invalid alphabet, padding, or non-canonical bits).
    #[error("invalid base64url encoding")]
    InvalidBase64,

    /// Decoded byte length did not match the expected cryptographic size.
    #[error("invalid byte length: expected {expected}, got {actual}")]
    InvalidLength { expected: usize, actual: usize },

    /// Fragment exceeds the maximum allowed byte length.
    #[error("fragment length ({actual} bytes) exceeds {max}-byte limit")]
    FragmentTooLarge { actual: usize, max: usize },

    /// Decoded fragment bytes were not valid UTF-8.
    #[error("fragment payload is not valid UTF-8")]
    InvalidUtf8,

    /// Decoded fragment JSON did not match the pinned `{"h","k"}` schema.
    #[error("invalid fragment JSON schema")]
    InvalidJson,

    /// Host origin failed fail-closed `https://` validation.
    #[error("invalid https host origin: {reason}")]
    InvalidOrigin { reason: &'static str },

    /// Invite URL did not match `https://owoworkshop.dev/room/<id>#<fragment>`.
    #[error("invalid invite URL: {reason}")]
    InvalidInviteUrl { reason: &'static str },
}

/// Cryptographically random 128-bit opaque room identifier.
#[derive(Clone, Copy)]
pub struct RoomId([u8; ROOM_ID_BYTES]);

impl RoomId {
    /// Generates a fresh 128-bit `RoomId` from the OS CSPRNG.
    pub fn generate() -> Result<Self, TokenError> {
        let mut bytes = [0u8; ROOM_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| TokenError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Wraps raw 128-bit bytes into a `RoomId`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; ROOM_ID_BYTES]) -> Self {
        Self(bytes)
    }

    /// Returns the raw 128-bit identifier bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; ROOM_ID_BYTES] {
        &self.0
    }

    /// Encodes this `RoomId` as unpadded URL-safe base64 (22 ASCII characters).
    #[must_use]
    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Parses a `RoomId` from unpadded URL-safe base64.
    pub fn parse(encoded: &str) -> Result<Self, TokenError> {
        if encoded.is_empty() || encoded.len() > 64 {
            return Err(TokenError::InvalidLength {
                expected: ROOM_ID_BYTES,
                actual: encoded.len(),
            });
        }
        let decoded = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| TokenError::InvalidBase64)?;
        let actual = decoded.len();
        let bytes: [u8; ROOM_ID_BYTES] =
            decoded.try_into().map_err(|_| TokenError::InvalidLength {
                expected: ROOM_ID_BYTES,
                actual,
            })?;
        Ok(Self(bytes))
    }
}

impl ConstantTimeEq for RoomId {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.ct_eq(&other.0)
    }
}

impl PartialEq for RoomId {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.ct_eq(other))
    }
}

impl Eq for RoomId {}

impl fmt::Display for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl fmt::Debug for RoomId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RoomId").field(&self.encode()).finish()
    }
}

/// Cryptographically random 256-bit capability token stored in a `Zeroizing` buffer.
///
/// Equality uses [`subtle::ConstantTimeEq`], and both `Debug` and `Display` print
/// `[REDACTED]` so raw secret material cannot leak into logs or error chains.
#[derive(Clone)]
pub struct CapabilityToken(Zeroizing<[u8; CAPABILITY_TOKEN_BYTES]>);

impl CapabilityToken {
    /// Generates a fresh 256-bit `CapabilityToken` from the OS CSPRNG.
    pub fn generate() -> Result<Self, TokenError> {
        let mut bytes = Zeroizing::new([0u8; CAPABILITY_TOKEN_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(|e| TokenError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Wraps raw 256-bit secret bytes into a `Zeroizing` `CapabilityToken`.
    #[must_use]
    pub fn from_bytes(bytes: [u8; CAPABILITY_TOKEN_BYTES]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Encodes the token as unpadded URL-safe base64 inside a `Zeroizing<String>`.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(self.0.as_ref()))
    }

    /// Parses a 256-bit `CapabilityToken` from unpadded URL-safe base64.
    pub fn parse(encoded: &str) -> Result<Self, TokenError> {
        if encoded.is_empty() || encoded.len() > 128 {
            return Err(TokenError::InvalidLength {
                expected: CAPABILITY_TOKEN_BYTES,
                actual: encoded.len(),
            });
        }
        let decoded = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(encoded.as_bytes())
                .map_err(|_| TokenError::InvalidBase64)?,
        );
        if decoded.len() != CAPABILITY_TOKEN_BYTES {
            return Err(TokenError::InvalidLength {
                expected: CAPABILITY_TOKEN_BYTES,
                actual: decoded.len(),
            });
        }
        let mut bytes = Zeroizing::new([0u8; CAPABILITY_TOKEN_BYTES]);
        bytes.copy_from_slice(decoded.as_slice());
        Ok(Self(bytes))
    }

    /// Constant-time verification against another `CapabilityToken`.
    #[must_use]
    pub fn verify(&self, candidate: &Self) -> bool {
        bool::from(self.ct_eq(candidate))
    }

    /// Returns the underlying secret bytes for explicit cryptographic use.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; CAPABILITY_TOKEN_BYTES] {
        &self.0
    }
}

impl ConstantTimeEq for CapabilityToken {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.as_ref().ct_eq(other.0.as_ref())
    }
}

impl PartialEq for CapabilityToken {
    fn eq(&self, other: &Self) -> bool {
        self.verify(other)
    }
}

impl Eq for CapabilityToken {}

impl fmt::Debug for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Validates that `origin` is a strict `https://<host>[:<port>]` origin with zero
/// whitespace, control characters, userinfo (`@`), path, query, or fragment.
pub fn validate_https_origin(origin: &str) -> Result<(), TokenError> {
    if origin.is_empty() {
        return Err(TokenError::InvalidOrigin {
            reason: "origin must not be empty",
        });
    }
    if origin.len() > MAX_ORIGIN_BYTES {
        return Err(TokenError::InvalidOrigin {
            reason: "origin exceeds maximum length",
        });
    }
    if origin
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return Err(TokenError::InvalidOrigin {
            reason: "origin contains invalid or non-ASCII characters",
        });
    }
    let Some(authority) = origin.strip_prefix("https://") else {
        return Err(TokenError::InvalidOrigin {
            reason: "origin must start with https://",
        });
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
        || authority.contains('\\')
    {
        return Err(TokenError::InvalidOrigin {
            reason: "origin authority must be host[:port] with no userinfo, path, query, or fragment",
        });
    }
    validate_authority_host_port(authority)
}

fn validate_authority_host_port(authority: &str) -> Result<(), TokenError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6_host, after_bracket)) = rest.split_once(']') else {
            return Err(TokenError::InvalidOrigin {
                reason: "unclosed IPv6 bracket in origin",
            });
        };
        if ipv6_host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(TokenError::InvalidOrigin {
                reason: "invalid IPv6 literal in origin",
            });
        }
        if let Some(port_str) = after_bracket.strip_prefix(':') {
            validate_port(port_str)?;
        } else if !after_bracket.is_empty() {
            return Err(TokenError::InvalidOrigin {
                reason: "unexpected trailing characters after IPv6 literal",
            });
        }
        return Ok(());
    }

    let (host, port_opt) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() || host.contains(':') {
        return Err(TokenError::InvalidOrigin {
            reason: "invalid host in origin",
        });
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err(TokenError::InvalidOrigin {
            reason: "malformed host label in origin",
        });
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(TokenError::InvalidOrigin {
            reason: "host contains disallowed characters",
        });
    }
    if let Some(port_str) = port_opt {
        validate_port(port_str)?;
    }
    Ok(())
}

fn validate_port(port_str: &str) -> Result<(), TokenError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(TokenError::InvalidOrigin {
            reason: "invalid port in origin",
        });
    }
    let port: u16 = port_str.parse().map_err(|_| TokenError::InvalidOrigin {
        reason: "port out of u16 range",
    })?;
    if port == 0 {
        return Err(TokenError::InvalidOrigin {
            reason: "port must be non-zero",
        });
    }
    Ok(())
}

/// Pinned `#fragment` wire schema: `JSON {"h":"<host>","k":"<capability_token>"}`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FragmentWire {
    h: String,
    k: String,
}

impl Drop for FragmentWire {
    fn drop(&mut self) {
        self.k.zeroize();
    }
}

/// Decoded `#fragment` payload carrying the validated `https://` host origin and 256-bit token.
#[derive(Clone, PartialEq, Eq)]
pub struct InvitePayload {
    host: String,
    token: CapabilityToken,
}

impl InvitePayload {
    /// Constructs a validated `InvitePayload` for the given `https://` host origin and token.
    pub fn new(host: impl Into<String>, token: CapabilityToken) -> Result<Self, TokenError> {
        let host = host.into();
        validate_https_origin(&host)?;
        Ok(Self { host, token })
    }

    /// Returns the validated `https://` host origin (`"h"`).
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the 256-bit [`CapabilityToken`] (`"k"`).
    #[must_use]
    pub fn token(&self) -> &CapabilityToken {
        &self.token
    }

    /// Encodes the payload as `base64url(JSON {"h":"<host>","k":"<capability_token>"})`.
    pub fn encode_fragment(&self) -> Result<Zeroizing<String>, TokenError> {
        let token_str = self.token.encode();
        let wire = FragmentWire {
            h: self.host.clone(),
            k: token_str.as_str().to_owned(),
        };
        let json_bytes =
            Zeroizing::new(serde_json::to_vec(&wire).map_err(|_| TokenError::InvalidJson)?);
        let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(json_bytes.as_slice()));
        if encoded.len() > MAX_FRAGMENT_BYTES {
            return Err(TokenError::FragmentTooLarge {
                actual: encoded.len(),
                max: MAX_FRAGMENT_BYTES,
            });
        }
        Ok(encoded)
    }

    /// Decodes a `base64url(JSON {"h":"<host>","k":"<capability_token>"})` fragment fail-closed.
    pub fn decode_fragment(fragment: &str) -> Result<Self, TokenError> {
        if fragment.is_empty() {
            return Err(TokenError::InvalidBase64);
        }
        if fragment.len() > MAX_FRAGMENT_BYTES {
            return Err(TokenError::FragmentTooLarge {
                actual: fragment.len(),
                max: MAX_FRAGMENT_BYTES,
            });
        }
        let raw = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(fragment.as_bytes())
                .map_err(|_| TokenError::InvalidBase64)?,
        );
        let json_str = std::str::from_utf8(raw.as_slice()).map_err(|_| TokenError::InvalidUtf8)?;
        let wire: FragmentWire =
            serde_json::from_str(json_str).map_err(|_| TokenError::InvalidJson)?;
        validate_https_origin(&wire.h)?;
        let token = CapabilityToken::parse(wire.k.as_str())?;
        Ok(Self {
            host: wire.h.clone(),
            token,
        })
    }
}

impl fmt::Debug for InvitePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InvitePayload")
            .field("host", &self.host)
            .field("token", &REDACTED)
            .finish()
    }
}

/// Complete universal invite URL (`https://owoworkshop.dev/room/<id>#<base64url>`) held in
/// `Zeroizing<String>` with `[REDACTED]` `Debug` and `Display`.
#[derive(Clone)]
pub struct InviteUrl(Zeroizing<String>);

impl InviteUrl {
    /// Exposes the full URL string for explicit presentation to the host user.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for InviteUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for InviteUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Encodes `https://owoworkshop.dev/room/<id>#<base64url>` keeping the secret strictly in `#fragment`.
pub fn encode_invite_url(
    room_id: &RoomId,
    payload: &InvitePayload,
) -> Result<InviteUrl, TokenError> {
    let fragment = payload.encode_fragment()?;
    let mut url = Zeroizing::new(String::with_capacity(
        INVITE_URL_PREFIX.len() + 22 + 1 + fragment.len(),
    ));
    url.push_str(INVITE_URL_PREFIX);
    url.push_str(&room_id.encode());
    url.push('#');
    url.push_str(fragment.as_str());
    Ok(InviteUrl(url))
}

/// Decodes `https://owoworkshop.dev/room/<id>#<base64url>` fail-closed.
///
/// Rejects query strings, extra path segments, missing fragments, or non-canonical prefixes.
pub fn decode_invite_url(url: &str) -> Result<(RoomId, InvitePayload), TokenError> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(TokenError::InvalidInviteUrl {
            reason: "URL contains whitespace or control characters",
        });
    }
    let Some(rest) = url.strip_prefix(INVITE_URL_PREFIX) else {
        return Err(TokenError::InvalidInviteUrl {
            reason: "URL must start with https://owoworkshop.dev/room/",
        });
    };
    let Some((id_part, fragment)) = rest.split_once('#') else {
        return Err(TokenError::InvalidInviteUrl {
            reason: "URL is missing #fragment payload",
        });
    };
    if id_part.contains('?') || id_part.contains('/') {
        return Err(TokenError::InvalidInviteUrl {
            reason: "URL path must not contain query string or extra segments",
        });
    }
    if fragment.contains('#') {
        return Err(TokenError::InvalidInviteUrl {
            reason: "URL contains multiple # fragments",
        });
    }
    let room_id = RoomId::parse(id_part)?;
    let payload = InvitePayload::decode_fragment(fragment)?;
    Ok((room_id, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_id_and_capability_token_generation_and_roundtrip() -> Result<(), TokenError> {
        let id1 = RoomId::generate()?;
        let id2 = RoomId::generate()?;
        assert_eq!(id1.as_bytes().len(), 16);
        assert_ne!(id1, id2);

        let encoded_id = id1.encode();
        assert_eq!(encoded_id.len(), 22);
        assert!(!encoded_id.contains('='));
        assert_eq!(RoomId::parse(&encoded_id)?, id1);

        let tok1 = CapabilityToken::generate()?;
        let tok2 = CapabilityToken::generate()?;
        assert_eq!(tok1.as_bytes().len(), 32);
        assert!(!tok1.verify(&tok2));
        assert!(tok1.verify(&tok1));

        let encoded_tok = tok1.encode();
        assert_eq!(encoded_tok.len(), 43);
        assert!(!encoded_tok.contains('='));
        let parsed_tok = CapabilityToken::parse(encoded_tok.as_str())?;
        assert!(tok1.verify(&parsed_tok));
        assert!(bool::from(tok1.ct_eq(&parsed_tok)));
        assert!(!bool::from(tok1.ct_eq(&tok2)));
        Ok(())
    }

    #[test]
    fn debug_and_display_redact_secrets() -> Result<(), TokenError> {
        let tok = CapabilityToken::from_bytes([0xAB; 32]);
        let raw_encoded = tok.encode();
        let dbg_tok = format!("{tok:?}");
        let disp_tok = format!("{tok}");
        assert_eq!(dbg_tok, "[REDACTED]");
        assert_eq!(disp_tok, "[REDACTED]");
        assert!(!dbg_tok.contains(raw_encoded.as_str()));
        assert!(!dbg_tok.contains("171"));

        let payload = InvitePayload::new("https://room.tail1234.ts.net", tok.clone())?;
        let dbg_payload = format!("{payload:?}");
        assert!(dbg_payload.contains("[REDACTED]"));
        assert!(!dbg_payload.contains(raw_encoded.as_str()));

        let room_id = RoomId::from_bytes([0x11; 16]);
        let invite = encode_invite_url(&room_id, &payload)?;
        assert_eq!(format!("{invite:?}"), "[REDACTED]");
        assert_eq!(format!("{invite}"), "[REDACTED]");
        Ok(())
    }

    #[test]
    fn invite_url_roundtrip_and_fragment_schema() -> Result<(), TokenError> {
        let room_id = RoomId::generate()?;
        let tok = CapabilityToken::generate()?;
        let payload = InvitePayload::new("https://my-mac.tail1234.ts.net:8443", tok.clone())?;
        let invite = encode_invite_url(&room_id, &payload)?;

        let url_str = invite.expose_secret();
        assert!(url_str.starts_with(INVITE_URL_PREFIX));
        assert!(!url_str.contains('?'));

        let Some((before_hash, fragment)) = url_str.split_once('#') else {
            return Err(TokenError::InvalidInviteUrl {
                reason: "expected #fragment",
            });
        };
        assert!(!before_hash.contains(tok.encode().as_str()));
        assert!(!fragment.contains('='));

        // Verify pinned JSON schema: {"h":"<host>","k":"<capability_token>"}
        let decoded_json = URL_SAFE_NO_PAD
            .decode(fragment.as_bytes())
            .map_err(|_| TokenError::InvalidBase64)?;
        let val: serde_json::Value =
            serde_json::from_slice(&decoded_json).map_err(|_| TokenError::InvalidJson)?;
        assert_eq!(
            val.get("h").and_then(serde_json::Value::as_str),
            Some("https://my-mac.tail1234.ts.net:8443")
        );
        assert_eq!(
            val.get("k").and_then(serde_json::Value::as_str),
            Some(tok.encode().as_str())
        );
        assert_eq!(val.as_object().map(serde_json::Map::len), Some(2));

        let (parsed_id, parsed_payload) = decode_invite_url(url_str)?;
        assert_eq!(parsed_id, room_id);
        assert_eq!(parsed_payload.host(), "https://my-mac.tail1234.ts.net:8443");
        assert!(parsed_payload.token().verify(&tok));
        Ok(())
    }

    #[test]
    fn malformed_urls_and_fragments_fail_closed() -> Result<(), TokenError> {
        let tok = CapabilityToken::generate()?;
        let id = RoomId::generate()?;

        // Reject bad origins
        for bad_origin in [
            "",
            "http://example.com",
            "javascript:alert(1)",
            "data:text/html,hi",
            "file:///etc/passwd",
            "//example.com",
            "https://user:pass@example.com",
            "https://example.com/path",
            "https://example.com?a=1",
            "https://example.com#frag",
            "https://example.com:0",
            "https://example.com:99999",
            "https://bad host.com",
            "https://[not-ipv6]",
        ] {
            assert!(
                InvitePayload::new(bad_origin, tok.clone()).is_err(),
                "expected origin rejection for {bad_origin:?}"
            );
        }

        // Valid IPv6 origin accepted
        let v6 = InvitePayload::new("https://[fd00::1]:8443", tok.clone())?;
        assert_eq!(v6.host(), "https://[fd00::1]:8443");

        // Reject query string in invite URL
        let frag = v6.encode_fragment()?;
        let with_query = format!(
            "{INVITE_URL_PREFIX}{}?k=leak#{}",
            id.encode(),
            frag.as_str()
        );
        assert!(decode_invite_url(&with_query).is_err());

        // Reject missing fragment
        let no_frag = format!("{INVITE_URL_PREFIX}{}", id.encode());
        assert!(decode_invite_url(&no_frag).is_err());

        // Reject wrong prefix
        let wrong_prefix = format!(
            "https://evil.example/room/{}#{}",
            id.encode(),
            frag.as_str()
        );
        assert!(decode_invite_url(&wrong_prefix).is_err());

        // Reject extra JSON keys in fragment
        let extra_json = format!(
            r#"{{"h":"https://a.example","k":"{}","extra":1}}"#,
            tok.encode().as_str()
        );
        let extra_frag = URL_SAFE_NO_PAD.encode(extra_json.as_bytes());
        assert_eq!(
            InvitePayload::decode_fragment(&extra_frag),
            Err(TokenError::InvalidJson)
        );

        // Reject missing JSON key
        let missing_json = r#"{"h":"https://a.example"}"#;
        let missing_frag = URL_SAFE_NO_PAD.encode(missing_json.as_bytes());
        assert_eq!(
            InvitePayload::decode_fragment(&missing_frag),
            Err(TokenError::InvalidJson)
        );

        // Reject invalid UTF-8 inside base64url
        let bad_utf8_frag = URL_SAFE_NO_PAD.encode([0xFF, 0xFE, 0xFD]);
        assert_eq!(
            InvitePayload::decode_fragment(&bad_utf8_frag),
            Err(TokenError::InvalidUtf8)
        );

        // Reject padded base64
        let padded = format!("{}=", frag.as_str());
        assert_eq!(
            InvitePayload::decode_fragment(&padded),
            Err(TokenError::InvalidBase64)
        );

        // Reject oversized fragment
        let oversized = "A".repeat(MAX_FRAGMENT_BYTES + 1);
        assert_eq!(
            InvitePayload::decode_fragment(&oversized),
            Err(TokenError::FragmentTooLarge {
                actual: MAX_FRAGMENT_BYTES + 1,
                max: MAX_FRAGMENT_BYTES,
            })
        );
        Ok(())
    }

    #[test]
    fn fuzz_fragment_decoder_never_panics_on_hostile_inputs() {
        // Deterministic PRNG (xorshift64*) exercising 5,000 hostile inputs
        let mut state: u64 = 0x524F_4F4D_544F_4B45;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let alphabet =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_+/={}\":.,\\ \t\r\n\0";
        for i in 0..5_000usize {
            let len = (next_u64() as usize) % 256;
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                let idx = (next_u64() as usize) % alphabet.len();
                s.push(char::from(alphabet[idx]));
            }
            let _ = InvitePayload::decode_fragment(&s);
            let url = format!("{INVITE_URL_PREFIX}{s}#{s}");
            let _ = decode_invite_url(&url);
            if i % 500 == 0 {
                // Also test raw random bytes base64url-encoded
                let raw: Vec<u8> = (0..len).map(|_| (next_u64() & 0xFF) as u8).collect();
                let b64 = URL_SAFE_NO_PAD.encode(&raw);
                let _ = InvitePayload::decode_fragment(&b64);
            }
        }
    }
}
