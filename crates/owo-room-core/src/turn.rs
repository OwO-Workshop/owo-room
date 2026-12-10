//! Optional BYO coturn ephemeral credential generation (`draft-uberti-behave-turn-rest-00`)
//! and WebRTC `IceServer` definitions for OwO Room.
//!
//! Secrets are never stored in `room.toml`, never printed in `Debug` or `Display` output,
//! and always zeroized in memory on drop.

use std::fmt;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::config::TurnConfig;
use crate::token::REDACTED;

type HmacSha1 = Hmac<Sha1>;

/// Default ephemeral TURN credential TTL in seconds (1 hour).
pub const DEFAULT_TURN_TTL_SECS: u64 = 3_600;

/// Minimum allowed TURN credential TTL in seconds (1 minute).
pub const MIN_TURN_TTL_SECS: u64 = 60;

/// Maximum allowed TURN credential TTL in seconds (24 hours).
pub const MAX_TURN_TTL_SECS: u64 = 86_400;

/// Maximum accepted `peer_id` length in bytes for `<expiry>:<peer_id>` usernames.
pub const MAX_PEER_ID_BYTES: usize = 128;

/// Hard wall-clock timeout for macOS Keychain CLI lookup.
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum BYO TURN shared secret size accepted from macOS Keychain (4 KiB).
const MAX_KEYCHAIN_SECRET_BYTES: usize = 4_096;

/// Maximum stderr bytes captured from `/usr/bin/security`.
const MAX_KEYCHAIN_STDERR_BYTES: u64 = 4_096;

/// Poll interval while waiting for the bounded macOS Keychain CLI lookup.
const KEYCHAIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Typed fail-closed errors for BYO TURN credential provisioning.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TurnError {
    /// Configured credential TTL is outside `[MIN_TURN_TTL_SECS, MAX_TURN_TTL_SECS]`.
    #[error(
        "TURN credential TTL ({ttl_secs}s) must be in {MIN_TURN_TTL_SECS}..={MAX_TURN_TTL_SECS}"
    )]
    InvalidTtl { ttl_secs: u64 },

    /// `peer_id` failed strict validation (empty, too long, contains `:`, whitespace, or non-ASCII).
    #[error("invalid peer_id for TURN credential: {reason}")]
    InvalidPeerId { reason: &'static str },

    /// System clock returned a timestamp before the Unix epoch or overflowed expiry calculation.
    #[error("clock error computing TURN credential expiry: {reason}")]
    ClockError { reason: &'static str },

    /// Keychain lookup did not find a shared secret for the configured service/account.
    #[error("BYO TURN shared secret not found in macOS Keychain for service `{service}`")]
    SecretNotFound { service: String },

    /// Keychain returned an empty shared secret.
    #[error("BYO TURN shared secret in macOS Keychain must not be empty")]
    EmptySecret,

    /// Underlying Keychain backend failed or timed out.
    #[error("failed to read BYO TURN shared secret from macOS Keychain: {reason}")]
    KeychainUnavailable { reason: String },

    /// Configured TURN/STUN URL has an unsupported scheme.
    #[error("unsupported ICE server URL scheme: `{url}`")]
    UnsupportedUrlScheme { url: String },

    /// HMAC-SHA1 key initialization failed (unreachable for arbitrary-length HMAC keys).
    #[error("HMAC-SHA1 initialization failed")]
    CryptoFailure,
}

/// Zeroized, redacted BYO TURN shared secret loaded from macOS Keychain.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnSecret(Zeroizing<Vec<u8>>);

impl TurnSecret {
    /// Wraps raw shared-secret bytes, rejecting empty secrets.
    pub fn new(bytes: Vec<u8>) -> Result<Self, TurnError> {
        if bytes.is_empty() {
            return Err(TurnError::EmptySecret);
        }
        Ok(Self(Zeroizing::new(bytes)))
    }

    /// Exposes the raw shared-secret bytes for cryptographic signing.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl fmt::Debug for TurnSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for TurnSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// Zeroized, redacted ephemeral TURN credential string (`base64(HMAC-SHA1(secret, username))`).
#[derive(Clone, PartialEq, Eq)]
pub struct TurnCredential(Zeroizing<String>);

impl Serialize for TurnCredential {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for TurnCredential {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::new(raw))
    }
}

impl TurnCredential {
    /// Wraps an ephemeral credential string.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Exposes the credential string for WebRTC ICE configuration serialization.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for TurnCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for TurnCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// WebRTC `RTCIceServer` entry shared between `owo-room-core`, `owo-room-server`, and clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceServer {
    /// One or more `stun:`, `stuns:`, `turn:`, or `turns:` server URIs.
    pub urls: Vec<String>,
    /// Ephemeral `draft-uberti-behave-turn-rest-00` username (`<expiry_unix>:<peer_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Ephemeral Base64 HMAC-SHA1 credential (redacted in `Debug` / `Display`, zeroized on drop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<TurnCredential>,
}

/// Mockable clock abstraction for deterministic credential expiry testing.
pub trait Clock: Send + Sync {
    /// Returns the current Unix timestamp in seconds.
    fn now_unix_secs(&self) -> Result<u64, TurnError>;
}

/// Production wall-clock implementation backed by [`SystemTime::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_secs(&self) -> Result<u64, TurnError> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .map_err(|_| TurnError::ClockError {
                reason: "system clock is before UNIX_EPOCH",
            })
    }
}

/// Mockable secret provider for reading the BYO TURN shared secret from macOS Keychain.
pub trait TurnSecretProvider: Send + Sync {
    /// Loads the BYO TURN shared secret for `service` and optional `account`.
    fn load_shared_secret(
        &self,
        service: &str,
        account: Option<&str>,
    ) -> Result<TurnSecret, TurnError>;
}

/// Production macOS Keychain reader backed by `/usr/bin/security` with explicit argv arrays.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosKeychainSecretProvider;

impl TurnSecretProvider for MacosKeychainSecretProvider {
    fn load_shared_secret(
        &self,
        service: &str,
        account: Option<&str>,
    ) -> Result<TurnSecret, TurnError> {
        let mut args = vec![
            "find-generic-password".to_string(),
            "-s".to_string(),
            service.to_string(),
        ];
        if let Some(acct) = account {
            args.push("-a".to_string());
            args.push(acct.to_string());
        }
        args.push("-w".to_string());

        let mut child = Command::new("/usr/bin/security")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| TurnError::KeychainUnavailable {
                reason: format!("failed to spawn /usr/bin/security: {err}"),
            })?;

        // Drain stdout and stderr concurrently with bounded buffers to prevent pipe deadlocks
        // and avoid Vec reallocation copies of secret bytes.
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_reader = thread::spawn(move || -> io::Result<Zeroizing<Vec<u8>>> {
            let mut buf = Zeroizing::new(Vec::with_capacity(MAX_KEYCHAIN_SECRET_BYTES + 2));
            if let Some(pipe) = stdout_pipe {
                pipe.take((MAX_KEYCHAIN_SECRET_BYTES + 2) as u64)
                    .read_to_end(&mut buf)?;
            }
            Ok(buf)
        });
        let stderr_reader = thread::spawn(move || -> io::Result<String> {
            let mut text = String::new();
            if let Some(pipe) = stderr_pipe {
                pipe.take(MAX_KEYCHAIN_STDERR_BYTES)
                    .read_to_string(&mut text)?;
            }
            Ok(text)
        });

        let Some(deadline) = Instant::now().checked_add(KEYCHAIN_TIMEOUT) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TurnError::KeychainUnavailable {
                reason: "Keychain lookup timeout overflowed monotonic clock".to_string(),
            });
        };
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdout_reader.join();
                        let _ = stderr_reader.join();
                        return Err(TurnError::KeychainUnavailable {
                            reason: "macOS Keychain lookup timed out".to_string(),
                        });
                    }
                    thread::sleep(KEYCHAIN_POLL_INTERVAL);
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(TurnError::KeychainUnavailable {
                        reason: format!("failed waiting on /usr/bin/security: {err}"),
                    });
                }
            }
        };

        let mut stdout_buf = stdout_reader
            .join()
            .map_err(|_| TurnError::KeychainUnavailable {
                reason: "Keychain stdout reader thread failed".to_string(),
            })?
            .map_err(|err| TurnError::KeychainUnavailable {
                reason: format!("failed reading Keychain stdout: {err}"),
            })?;
        let stderr_text = stderr_reader
            .join()
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();

        if !status.success() {
            // Exit code 44 is errSecItemNotFound in `/usr/bin/security`.
            if status.code() == Some(44) {
                return Err(TurnError::SecretNotFound {
                    service: service.to_string(),
                });
            }
            let summary = stderr_text.trim();
            return Err(TurnError::KeychainUnavailable {
                reason: if summary.is_empty() {
                    format!("security exited with status {status}")
                } else {
                    summary.to_string()
                },
            });
        }

        // `/usr/bin/security -w` appends a trailing newline; strip at most one `\n` and optional `\r`.
        if stdout_buf.last() == Some(&b'\n') {
            stdout_buf.pop();
            if stdout_buf.last() == Some(&b'\r') {
                stdout_buf.pop();
            }
        }
        if stdout_buf.len() > MAX_KEYCHAIN_SECRET_BYTES {
            return Err(TurnError::KeychainUnavailable {
                reason: format!(
                    "BYO TURN shared secret exceeds {MAX_KEYCHAIN_SECRET_BYTES}-byte limit"
                ),
            });
        }

        TurnSecret::new(std::mem::take(&mut *stdout_buf))
    }
}

/// Validates a `peer_id` for inclusion in `<expiry_unix>:<peer_id>`.
///
/// Rejects empty strings, strings exceeding [`MAX_PEER_ID_BYTES`], colons (`:`),
/// whitespace, control characters, and non-ASCII bytes.
pub fn validate_peer_id(peer_id: &str) -> Result<(), TurnError> {
    if peer_id.is_empty() {
        return Err(TurnError::InvalidPeerId {
            reason: "peer_id must not be empty",
        });
    }
    if peer_id.len() > MAX_PEER_ID_BYTES {
        return Err(TurnError::InvalidPeerId {
            reason: "peer_id exceeds 128-byte limit",
        });
    }
    if peer_id.bytes().any(|b| !b.is_ascii_graphic() || b == b':') {
        return Err(TurnError::InvalidPeerId {
            reason: "peer_id must contain only printable ASCII characters excluding ':' and whitespace",
        });
    }
    Ok(())
}

/// Computes a `draft-uberti-behave-turn-rest-00` `(username, credential)` pair.
///
/// - `username` = `<expiry_unix>:<peer_id>` where `expiry_unix = now_unix_secs + ttl_secs`
/// - `credential` = `base64(HMAC-SHA1(shared_secret, username))`
pub fn generate_turn_rest_credentials(
    shared_secret: &TurnSecret,
    peer_id: &str,
    now_unix_secs: u64,
    ttl_secs: u64,
) -> Result<(String, TurnCredential), TurnError> {
    if !(MIN_TURN_TTL_SECS..=MAX_TURN_TTL_SECS).contains(&ttl_secs) {
        return Err(TurnError::InvalidTtl { ttl_secs });
    }
    validate_peer_id(peer_id)?;

    let expiry = now_unix_secs
        .checked_add(ttl_secs)
        .ok_or(TurnError::ClockError {
            reason: "TURN expiry timestamp overflowed u64",
        })?;
    let username = format!("{expiry}:{peer_id}");

    let mut mac =
        HmacSha1::new_from_slice(shared_secret.as_bytes()).map_err(|_| TurnError::CryptoFailure)?;
    mac.update(username.as_bytes());
    let mut digest = mac.finalize().into_bytes();
    let encoded = BASE64_STANDARD.encode(digest);
    digest.zeroize();

    Ok((username, TurnCredential::new(encoded)))
}

/// Provider producing WebRTC [`IceServer`] entries from `[turn]` config and Keychain secrets.
pub struct TurnCredentialProvider {
    config: TurnConfig,
    ttl_secs: u64,
    secret_provider: Arc<dyn TurnSecretProvider>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for TurnCredentialProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnCredentialProvider")
            .field("enabled", &self.config.enabled)
            .field("url_count", &self.config.urls.len())
            .field("ttl_secs", &self.ttl_secs)
            .field(
                "credential_keychain_service",
                &self.config.credential_keychain_service,
            )
            .finish()
    }
}

impl TurnCredentialProvider {
    /// Creates a provider using the default macOS Keychain secret provider, system clock,
    /// and [`DEFAULT_TURN_TTL_SECS`].
    pub fn new(config: TurnConfig) -> Result<Self, TurnError> {
        Self::with_dependencies(
            config,
            DEFAULT_TURN_TTL_SECS,
            Arc::new(MacosKeychainSecretProvider),
            Arc::new(SystemClock),
        )
    }

    /// Creates a provider with explicit TTL, secret provider, and clock (for tests and simulations).
    pub fn with_dependencies(
        config: TurnConfig,
        ttl_secs: u64,
        secret_provider: Arc<dyn TurnSecretProvider>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, TurnError> {
        if !(MIN_TURN_TTL_SECS..=MAX_TURN_TTL_SECS).contains(&ttl_secs) {
            return Err(TurnError::InvalidTtl { ttl_secs });
        }
        Ok(Self {
            config,
            ttl_secs,
            secret_provider,
            clock,
        })
    }

    /// Returns whether optional BYO TURN/STUN is enabled with at least one server URL.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.config.enabled && !self.config.urls.is_empty()
    }

    /// Returns the configured credential TTL in seconds.
    #[must_use]
    pub const fn ttl_secs(&self) -> u64 {
        self.ttl_secs
    }

    /// Emits [`IceServer`] entries for `peer_id`.
    ///
    /// Returns an empty `Vec` (without touching Keychain) when `[turn]` is disabled or has no URLs.
    /// When enabled, `stun:` / `stuns:` URLs are emitted without credentials, and `turn:` / `turns:`
    /// URLs receive fresh `draft-uberti-behave-turn-rest-00` HMAC-SHA1 credentials.
    pub fn ice_servers_for_peer(&self, peer_id: &str) -> Result<Vec<IceServer>, TurnError> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }

        let mut stun_urls = Vec::new();
        let mut turn_urls = Vec::new();
        for url in &self.config.urls {
            if url.starts_with("stun:") || url.starts_with("stuns:") {
                stun_urls.push(url.clone());
            } else if url.starts_with("turn:") || url.starts_with("turns:") {
                turn_urls.push(url.clone());
            } else {
                return Err(TurnError::UnsupportedUrlScheme { url: url.clone() });
            }
        }

        let mut servers = Vec::new();
        if !stun_urls.is_empty() {
            servers.push(IceServer {
                urls: stun_urls,
                username: None,
                credential: None,
            });
        }

        if !turn_urls.is_empty() {
            validate_peer_id(peer_id)?;
            let now = self.clock.now_unix_secs()?;
            let secret = self.secret_provider.load_shared_secret(
                &self.config.credential_keychain_service,
                self.config.username.as_deref(),
            )?;
            let (username, credential) =
                generate_turn_rest_credentials(&secret, peer_id, now, self.ttl_secs)?;
            servers.push(IceServer {
                urls: turn_urls,
                username: Some(username),
                credential: Some(credential),
            });
        }

        Ok(servers)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::*;

    struct FixedClock(AtomicU64);

    impl FixedClock {
        fn new(now: u64) -> Self {
            Self(AtomicU64::new(now))
        }

        fn advance(&self, delta: u64) {
            self.0.fetch_add(delta, Ordering::SeqCst);
        }
    }

    impl Clock for FixedClock {
        fn now_unix_secs(&self) -> Result<u64, TurnError> {
            Ok(self.0.load(Ordering::SeqCst))
        }
    }

    struct MockSecretProvider {
        secret: Option<Vec<u8>>,
        calls: AtomicUsize,
    }

    impl MockSecretProvider {
        fn with_secret(secret: &[u8]) -> Self {
            Self {
                secret: Some(secret.to_vec()),
                calls: AtomicUsize::new(0),
            }
        }

        fn missing() -> Self {
            Self {
                secret: None,
                calls: AtomicUsize::new(0),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl TurnSecretProvider for MockSecretProvider {
        fn load_shared_secret(
            &self,
            service: &str,
            _account: Option<&str>,
        ) -> Result<TurnSecret, TurnError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &self.secret {
                Some(bytes) => TurnSecret::new(bytes.clone()),
                None => Err(TurnError::SecretNotFound {
                    service: service.to_string(),
                }),
            }
        }
    }

    fn enabled_turn_config() -> TurnConfig {
        TurnConfig {
            enabled: true,
            urls: vec![
                "turns:turn.example.org:5349?transport=tcp".to_string(),
                "turn:turn.example.org:3478?transport=udp".to_string(),
            ],
            username: Some("coturn-account".to_string()),
            credential_keychain_service: "dev.constdecimalserrno.owo-room.turn".to_string(),
        }
    }

    #[test]
    fn rfc_and_coturn_hmac_sha1_test_vector() -> Result<(), TurnError> {
        // Known coturn `draft-uberti-behave-turn-rest-00` test vector:
        // secret = "north", username = "1700003600:peer-alice"
        // Verified against Python `base64.b64encode(hmac.new(b"north", b"1700003600:peer-alice", hashlib.sha1).digest())`.
        let secret = TurnSecret::new(b"north".to_vec())?;
        let (username, cred) =
            generate_turn_rest_credentials(&secret, "peer-alice", 1_700_000_000, 3_600)?;
        assert_eq!(username, "1700003600:peer-alice");
        assert_eq!(cred.expose_secret(), "gCi1w8NAhBzqp7l7jVciAkpfODY=");

        // RFC 2202 Test Case 1 verification via raw HMAC-SHA1:
        // key = 0x0b * 20, data = "Hi There" -> base64("thcxhlUFcmTii8C2+zeMjvFGvgA=")
        let mut mac =
            HmacSha1::new_from_slice(&[0x0b; 20]).map_err(|_| TurnError::CryptoFailure)?;
        mac.update(b"Hi There");
        let digest = mac.finalize().into_bytes();
        assert_eq!(
            BASE64_STANDARD.encode(digest),
            "thcxhlUFcmTii8C2+zeMjvFGvgA="
        );
        Ok(())
    }

    #[test]
    fn unconfigured_turn_emits_no_ice_servers_and_skips_keychain() -> Result<(), TurnError> {
        let secrets = Arc::new(MockSecretProvider::with_secret(b"super-secret-value"));
        let clock = Arc::new(FixedClock::new(1_700_000_000));
        let provider = TurnCredentialProvider::with_dependencies(
            TurnConfig::default(),
            DEFAULT_TURN_TTL_SECS,
            secrets.clone(),
            clock,
        )?;

        assert!(!provider.is_enabled());
        let servers = provider.ice_servers_for_peer("peer-1")?;
        assert!(servers.is_empty());
        assert_eq!(secrets.call_count(), 0);
        Ok(())
    }

    #[test]
    fn configured_turn_emits_ephemeral_credentials_and_redacts_debug() -> Result<(), TurnError> {
        let raw_secret = b"ultra-sensitive-coturn-shared-key";
        let secrets = Arc::new(MockSecretProvider::with_secret(raw_secret));
        let clock = Arc::new(FixedClock::new(1_700_000_000));
        let mut cfg = enabled_turn_config();
        cfg.urls.push("stun:stun.example.org:3478".to_string());

        let provider =
            TurnCredentialProvider::with_dependencies(cfg, 3_600, secrets.clone(), clock)?;

        let servers = provider.ice_servers_for_peer("peer-42")?;
        assert_eq!(secrets.call_count(), 1);
        assert_eq!(servers.len(), 2);

        // STUN entry has no credentials.
        assert_eq!(servers[0].urls, vec!["stun:stun.example.org:3478"]);
        assert!(servers[0].username.is_none());
        assert!(servers[0].credential.is_none());

        // TURN entry has ephemeral username + HMAC-SHA1 credential.
        assert_eq!(servers[1].username.as_deref(), Some("1700003600:peer-42"));
        let Some(cred) = &servers[1].credential else {
            return Err(TurnError::EmptySecret);
        };
        assert!(!cred.expose_secret().is_empty());

        // Debug & Display must redact both secret and credential.
        let secret_obj = TurnSecret::new(raw_secret.to_vec())?;
        assert_eq!(format!("{secret_obj:?}"), REDACTED);
        assert_eq!(format!("{secret_obj}"), REDACTED);
        assert_eq!(format!("{cred:?}"), REDACTED);
        assert_eq!(format!("{cred}"), REDACTED);

        let server_dbg = format!("{:?}", servers[1]);
        assert!(server_dbg.contains(REDACTED));
        assert!(!server_dbg.contains(cred.expose_secret()));
        assert!(!server_dbg.contains("ultra-sensitive-coturn-shared-key"));

        let provider_dbg = format!("{provider:?}");
        assert!(!provider_dbg.contains("ultra-sensitive-coturn-shared-key"));
        Ok(())
    }

    #[test]
    fn missing_keychain_secret_fails_closed() -> Result<(), TurnError> {
        let secrets = Arc::new(MockSecretProvider::missing());
        let clock = Arc::new(FixedClock::new(1_700_000_000));
        let provider = TurnCredentialProvider::with_dependencies(
            enabled_turn_config(),
            DEFAULT_TURN_TTL_SECS,
            secrets,
            clock,
        )?;

        let err = provider.ice_servers_for_peer("peer-1");
        assert!(matches!(err, Err(TurnError::SecretNotFound { .. })));
        Ok(())
    }

    #[test]
    fn invalid_ttl_and_expiry_overflow_fail_closed() -> Result<(), TurnError> {
        let secret = TurnSecret::new(b"secret".to_vec())?;
        assert!(matches!(
            generate_turn_rest_credentials(&secret, "peer-1", 1_700_000_000, 10),
            Err(TurnError::InvalidTtl { ttl_secs: 10 })
        ));
        assert!(matches!(
            generate_turn_rest_credentials(&secret, "peer-1", 1_700_000_000, 100_000),
            Err(TurnError::InvalidTtl { ttl_secs: 100_000 })
        ));
        assert!(matches!(
            generate_turn_rest_credentials(&secret, "peer-1", u64::MAX - 10, 3_600),
            Err(TurnError::ClockError { .. })
        ));
        Ok(())
    }

    #[test]
    fn simulation_multi_peer_unique_credentials_and_expiry_rollover() -> Result<(), TurnError> {
        let secrets = Arc::new(MockSecretProvider::with_secret(b"sim-turn-shared-secret"));
        let clock = Arc::new(FixedClock::new(1_700_000_000));
        let provider = TurnCredentialProvider::with_dependencies(
            enabled_turn_config(),
            600,
            secrets,
            clock.clone(),
        )?;

        let mut seen_usernames = HashSet::new();
        let mut seen_creds = HashSet::new();
        for idx in 0..16 {
            let peer = format!("peer-{idx}");
            let servers = provider.ice_servers_for_peer(&peer)?;
            let turn = &servers[0];
            let uname = turn.username.clone().unwrap_or_default();
            let cred = turn
                .credential
                .as_ref()
                .map(|c| c.expose_secret().to_string())
                .unwrap_or_default();
            assert!(seen_usernames.insert(uname));
            assert!(seen_creds.insert(cred));
        }

        // Advance clock past TTL and confirm rollover produces new username & credential.
        clock.advance(601);
        let rolled = provider.ice_servers_for_peer("peer-0")?;
        let new_uname = rolled[0].username.clone().unwrap_or_default();
        let new_cred = rolled[0]
            .credential
            .as_ref()
            .map(|c| c.expose_secret().to_string())
            .unwrap_or_default();
        assert_eq!(new_uname, "1700001201:peer-0");
        assert!(!seen_usernames.contains(&new_uname));
        assert!(!seen_creds.contains(&new_cred));
        Ok(())
    }

    #[test]
    fn fuzz_peer_id_inputs_never_panic_and_reject_invalid() -> Result<(), TurnError> {
        let secret = TurnSecret::new(b"fuzz-key".to_vec())?;
        let oversized = "a".repeat(MAX_PEER_ID_BYTES + 1);
        let invalid_cases = [
            "",
            "peer:with:colon",
            ":leading-colon",
            "trailing-colon:",
            "peer with space",
            "peer\twith\ttab",
            "peer\nnewline",
            "peer\0nul",
            "peer-é-unicode",
            "🚀",
            oversized.as_str(),
        ];
        for case in invalid_cases {
            let res = generate_turn_rest_credentials(&secret, case, 1_700_000_000, 3_600);
            assert!(
                matches!(res, Err(TurnError::InvalidPeerId { .. })),
                "expected InvalidPeerId for {case:?}, got {res:?}"
            );
        }

        // Deterministic pseudo-random fuzz corpus across ASCII + UTF-8 bytes.
        let mut seed: u64 = 0x5EED_CAFE_1234_5678;
        for _ in 0..500 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let len = (seed % 160) as usize;
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let byte = (seed >> 32) as u8;
                s.push(char::from(byte));
            }
            let res = generate_turn_rest_credentials(&secret, &s, 1_700_000_000, 3_600);
            let expected_valid = !s.is_empty()
                && s.len() <= MAX_PEER_ID_BYTES
                && s.bytes().all(|b| b.is_ascii_graphic() && b != b':');
            assert_eq!(res.is_ok(), expected_valid, "mismatch for fuzz input {s:?}");
        }
        Ok(())
    }
}
