//! Per-`(peer_id, mux_session_id)` Pillar 5 terminal co-working grant store (`[ROOM-12]`).
//!
//! Enforces:
//! - `ALLOW_UNAPPROVED_REMOTE_INPUT = false`: every `Watch` or `Drive` grant and every
//!   `Watch -> Drive` elevation requires a single-use Pillar 5 `apr_<32 lowercase hex>`
//!   [`ApprovalId`] consumed atomically on issuance.
//! - Bounded grant TTL (`0 < ttl <= 3600s`; zero or out-of-range TTLs fail closed).
//! - Zero-trust lookup by `(peer_id, mux_session_id)` without exposing whether an ungranted
//!   `mux_session_id` exists in `OwO Mux`.
//! - Immediate event broadcast to live `/ws/pty/*` streams on elevation, revocation, peer
//!   kick, or TTL expiration.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use owo_room_core::ALLOW_UNAPPROVED_REMOTE_INPUT;
use owo_room_core::approval::ApprovalId;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;

/// Maximum permitted lifetime of a single terminal co-working grant (`3600s` = 1 hour).
pub const MAX_PTY_GRANT_TTL_SECS: u64 = 3600;

/// Maximum permitted [`Duration`] for a terminal co-working grant.
pub const MAX_PTY_GRANT_TTL: Duration = Duration::from_secs(MAX_PTY_GRANT_TTL_SECS);

/// Bounded broadcast capacity for per-grant lifecycle events pushed to active PTY streams.
const GRANT_EVENT_CHANNEL_CAPACITY: usize = 16;

/// Scoped terminal co-working access mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyMode {
    /// Read-only terminal streaming; client stdin is hard-dropped at the WebSocket boundary.
    Watch,
    /// Explicitly approved interactive terminal input; requires a dedicated Pillar 5 approval.
    Drive,
}

impl PtyMode {
    /// Returns the canonical lowercase wire identifier (`"watch"` or `"drive"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Drive => "drive",
        }
    }

    /// Parses a wire mode identifier (`"watch"` or `"drive"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "watch" => Some(Self::Watch),
            "drive" => Some(Self::Drive),
            _ => None,
        }
    }
}

/// Optional expected binding registered for a Pillar 5 approval ID before grant issuance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyApprovalBinding {
    pub peer_id: String,
    pub mux_session_id: NonZeroU64,
    pub mode: PtyMode,
}

/// Active per-`(peer_id, mux_session_id)` terminal co-working grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyGrant {
    pub peer_id: String,
    pub mux_session_id: NonZeroU64,
    pub mode: PtyMode,
    pub expires_at: Instant,
    pub expires_at_unix_ms: u64,
    pub approval_id: ApprovalId,
    pub peer_label: Option<String>,
}

impl PtyGrant {
    /// Returns `true` when this grant has reached or passed its monotonic expiration time.
    #[must_use]
    pub fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }
}

/// Serializable public summary of an active [`PtyGrant`] (omits raw tokens/secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyGrantSummary {
    pub peer_id: String,
    pub mux_session_id: u64,
    pub mode: PtyMode,
    pub expires_at_unix_ms: u64,
    pub approval_id: String,
}

impl From<&PtyGrant> for PtyGrantSummary {
    fn from(grant: &PtyGrant) -> Self {
        Self {
            peer_id: grant.peer_id.clone(),
            mux_session_id: grant.mux_session_id.get(),
            mode: grant.mode,
            expires_at_unix_ms: grant.expires_at_unix_ms,
            approval_id: grant.approval_id.to_string(),
        }
    }
}

/// Real-time lifecycle event pushed to active `/ws/pty/*` streams for a `(peer_id, session_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantEvent {
    /// Host elevated an active `Watch` grant to `Drive` with a fresh Pillar 5 approval.
    Elevated {
        mode: PtyMode,
        approval_id: ApprovalId,
        expires_at: Instant,
        expires_at_unix_ms: u64,
    },
    /// Host or kill-switch revoked the grant (`revoke_grant`, `revoke_session`, `kick_peer`, `revoke_all`).
    Revoked { reason: String },
    /// Grant TTL elapsed.
    Expired,
}

/// Typed fail-closed errors returned by [`PtyGrantStore`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PtyGrantError {
    /// `peer_id` was empty or whitespace-only.
    #[error("peer_id must not be empty")]
    EmptyPeerId,

    /// Requested TTL was zero or exceeded `MAX_PTY_GRANT_TTL_SECS` (`3600s`).
    #[error("grant TTL must be between 1s and {MAX_PTY_GRANT_TTL_SECS}s (got {ttl_secs}s)")]
    InvalidTtl { ttl_secs: u64 },

    /// Supplied `approval_id` failed `apr_<32 lowercase hex>` format validation.
    #[error("invalid approval_id format (expected apr_<32 lowercase hex>)")]
    InvalidApprovalId,

    /// Supplied `approval_id` was already consumed by a previous grant or elevation.
    #[error("approval_id was already consumed (replay rejected)")]
    ApprovalReplay,

    /// Supplied `approval_id` was bound to a different `(peer_id, mux_session_id, mode)`.
    #[error("approval_id binding mismatch for requested (peer_id, mux_session_id, mode)")]
    ApprovalBindingMismatch,

    /// Elevation attempted without an existing active grant for `(peer_id, mux_session_id)`.
    #[error("no active grant found to elevate")]
    GrantNotFound,

    /// Existing grant had already expired before elevation.
    #[error("existing grant has expired")]
    GrantExpired,

    /// Internal mutex was poisoned.
    #[error("pty grant store lock poisoned")]
    LockPoisoned,
}

type GrantKey = (String, NonZeroU64);

struct StoredGrant {
    grant: PtyGrant,
    events_tx: broadcast::Sender<GrantEvent>,
}

#[derive(Default)]
struct GrantStoreInner {
    grants: HashMap<GrantKey, StoredGrant>,
    consumed_approvals: HashSet<ApprovalId>,
    expected_bindings: HashMap<ApprovalId, PtyApprovalBinding>,
}

/// Parameters required to issue a new [`PtyGrant`].
#[derive(Debug, Clone)]
pub struct PtyGrantRequest {
    pub peer_id: String,
    pub mux_session_id: NonZeroU64,
    pub mode: PtyMode,
    pub ttl: Duration,
    pub approval_id: ApprovalId,
    pub peer_label: Option<String>,
}

/// Thread-safe per-`(peer_id, mux_session_id)` Pillar 5 grant store.
#[derive(Default)]
pub struct PtyGrantStore {
    inner: Mutex<GrantStoreInner>,
}

impl PtyGrantStore {
    /// Creates an empty [`PtyGrantStore`].
    #[must_use]
    pub fn new() -> Self {
        const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
        Self::default()
    }

    /// Registers an expected Pillar 5 approval binding so issuance/elevation fails closed if
    /// `peer_id`, `mux_session_id`, or `mode` does not match the approved card.
    pub fn register_approval_binding(
        &self,
        approval_id: ApprovalId,
        binding: PtyApprovalBinding,
    ) -> Result<(), PtyGrantError> {
        let mut guard = self.inner.lock().map_err(|_| PtyGrantError::LockPoisoned)?;
        if guard.consumed_approvals.contains(&approval_id) {
            return Err(PtyGrantError::ApprovalReplay);
        }
        guard.expected_bindings.insert(approval_id, binding);
        Ok(())
    }

    /// Issues a new [`PtyGrant`] bound to a single-use Pillar 5 `approval_id`.
    ///
    /// Rejects empty `peer_id`, zero or `> 3600s` TTL, replayed `approval_id`, or mismatched
    /// registered binding.
    pub fn issue_grant(
        &self,
        req: PtyGrantRequest,
        now: Instant,
    ) -> Result<PtyGrant, PtyGrantError> {
        const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
        let PtyGrantRequest {
            peer_id,
            mux_session_id,
            mode,
            ttl,
            approval_id,
            peer_label,
        } = req;
        let peer_id = validate_peer_id(peer_id)?;
        validate_ttl(ttl)?;

        let expires_at = now.checked_add(ttl).ok_or(PtyGrantError::InvalidTtl {
            ttl_secs: ttl.as_secs(),
        })?;
        let expires_at_unix_ms =
            current_unix_ms().saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));

        let mut guard = self.inner.lock().map_err(|_| PtyGrantError::LockPoisoned)?;
        verify_and_consume_approval(&mut guard, approval_id, &peer_id, mux_session_id, mode)?;

        let grant = PtyGrant {
            peer_id: peer_id.clone(),
            mux_session_id,
            mode,
            expires_at,
            expires_at_unix_ms,
            approval_id,
            peer_label: sanitize_peer_label(peer_label),
        };

        let key = (peer_id, mux_session_id);
        if let Some(existing) = guard.grants.get_mut(&key) {
            existing.grant = grant.clone();
            let _ = existing.events_tx.send(GrantEvent::Elevated {
                mode,
                approval_id,
                expires_at,
                expires_at_unix_ms,
            });
        } else {
            let (events_tx, _) = broadcast::channel(GRANT_EVENT_CHANNEL_CAPACITY);
            guard.grants.insert(
                key,
                StoredGrant {
                    grant: grant.clone(),
                    events_tx,
                },
            );
        }

        Ok(grant)
    }

    /// Atomically elevates an existing active `Watch` grant to `Drive` using a fresh,
    /// unused Pillar 5 `approval_id`, broadcasting [`GrantEvent::Elevated`] to live streams.
    pub fn elevate_to_drive(
        &self,
        peer_id: &str,
        mux_session_id: NonZeroU64,
        ttl: Duration,
        new_approval_id: ApprovalId,
        now: Instant,
    ) -> Result<PtyGrant, PtyGrantError> {
        const { assert!(!ALLOW_UNAPPROVED_REMOTE_INPUT) };
        let peer_id = validate_peer_id(peer_id.to_owned())?;
        validate_ttl(ttl)?;

        let expires_at = now.checked_add(ttl).ok_or(PtyGrantError::InvalidTtl {
            ttl_secs: ttl.as_secs(),
        })?;
        let expires_at_unix_ms =
            current_unix_ms().saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));

        let mut guard = self.inner.lock().map_err(|_| PtyGrantError::LockPoisoned)?;
        let key = (peer_id.clone(), mux_session_id);

        let Some(existing_expired) = guard.grants.get(&key).map(|s| s.grant.is_expired(now)) else {
            return Err(PtyGrantError::GrantNotFound);
        };
        if existing_expired {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Expired);
            }
            return Err(PtyGrantError::GrantExpired);
        }

        verify_and_consume_approval(
            &mut guard,
            new_approval_id,
            &peer_id,
            mux_session_id,
            PtyMode::Drive,
        )?;

        let Some(stored) = guard.grants.get_mut(&key) else {
            return Err(PtyGrantError::GrantNotFound);
        };
        stored.grant.mode = PtyMode::Drive;
        stored.grant.expires_at = expires_at;
        stored.grant.expires_at_unix_ms = expires_at_unix_ms;
        stored.grant.approval_id = new_approval_id;
        let updated = stored.grant.clone();
        let _ = stored.events_tx.send(GrantEvent::Elevated {
            mode: PtyMode::Drive,
            approval_id: new_approval_id,
            expires_at,
            expires_at_unix_ms,
        });

        Ok(updated)
    }

    /// Zero-trust lookup of an active, unexpired grant for `(peer_id, mux_session_id)`.
    ///
    /// Returns `None` for both nonexistent sessions and ungranted/expired sessions without
    /// revealing whether `mux_session_id` exists in `OwO Mux`.
    #[must_use]
    pub fn lookup_active(
        &self,
        peer_id: &str,
        mux_session_id: NonZeroU64,
        now: Instant,
    ) -> Option<PtyGrant> {
        let mut guard = self.inner.lock().ok()?;
        let key = (peer_id.to_owned(), mux_session_id);
        let expired = guard.grants.get(&key)?.grant.is_expired(now);
        if expired {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Expired);
            }
            return None;
        }
        guard.grants.get(&key).map(|s| s.grant.clone())
    }

    /// Atomically verifies an active grant and subscribes to real-time [`GrantEvent`]s for
    /// a newly connected `/ws/pty/{session_id}` stream.
    #[must_use]
    pub fn lookup_and_subscribe(
        &self,
        peer_id: &str,
        mux_session_id: NonZeroU64,
        now: Instant,
    ) -> Option<(PtyGrant, broadcast::Receiver<GrantEvent>)> {
        let mut guard = self.inner.lock().ok()?;
        let key = (peer_id.to_owned(), mux_session_id);
        let expired = guard.grants.get(&key)?.grant.is_expired(now);
        if expired {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Expired);
            }
            return None;
        }
        let stored = guard.grants.get(&key)?;
        Some((stored.grant.clone(), stored.events_tx.subscribe()))
    }

    /// Revokes a single `(peer_id, mux_session_id)` grant and immediately notifies active streams.
    #[must_use]
    pub fn revoke_grant(
        &self,
        peer_id: &str,
        mux_session_id: NonZeroU64,
        reason: &str,
    ) -> Option<PtyGrant> {
        let mut guard = self.inner.lock().ok()?;
        let removed = guard.grants.remove(&(peer_id.to_owned(), mux_session_id))?;
        let _ = removed.events_tx.send(GrantEvent::Revoked {
            reason: reason.to_owned(),
        });
        Some(removed.grant)
    }

    /// Revokes all grants targeting `mux_session_id` (e.g. `owo_room_revoke_terminal_share`)
    /// and immediately notifies active streams.
    #[must_use]
    pub fn revoke_session(&self, mux_session_id: NonZeroU64, reason: &str) -> Vec<PtyGrant> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let keys: Vec<GrantKey> = guard
            .grants
            .keys()
            .filter(|(_, sid)| *sid == mux_session_id)
            .cloned()
            .collect();
        let mut revoked = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Revoked {
                    reason: reason.to_owned(),
                });
                revoked.push(removed.grant);
            }
        }
        revoked
    }

    /// Revokes all grants held by `peer_id` (e.g. on `kick_peer`) and immediately notifies
    /// active streams.
    #[must_use]
    pub fn revoke_peer(&self, peer_id: &str, reason: &str) -> Vec<PtyGrant> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let keys: Vec<GrantKey> = guard
            .grants
            .keys()
            .filter(|(pid, _)| pid == peer_id)
            .cloned()
            .collect();
        let mut revoked = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Revoked {
                    reason: reason.to_owned(),
                });
                revoked.push(removed.grant);
            }
        }
        revoked
    }

    /// Atomically revokes every active grant (called by [`crate::kill_switch::KillSwitch`]
    /// and `stop_room`), broadcasting [`GrantEvent::Revoked`] to all streams.
    #[must_use]
    pub fn revoke_all(&self, reason: &str) -> Vec<PtyGrant> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let drained: Vec<StoredGrant> = guard.grants.drain().map(|(_, v)| v).collect();
        let mut revoked = Vec::with_capacity(drained.len());
        for stored in drained {
            let _ = stored.events_tx.send(GrantEvent::Revoked {
                reason: reason.to_owned(),
            });
            revoked.push(stored.grant);
        }
        revoked
    }

    /// Sweeps all expired grants as of `now`, notifying active streams and returning the
    /// expired grants for audit logging.
    #[must_use]
    pub fn sweep_expired(&self, now: Instant) -> Vec<PtyGrant> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        let expired_keys: Vec<GrantKey> = guard
            .grants
            .iter()
            .filter(|(_, stored)| stored.grant.is_expired(now))
            .map(|(k, _)| k.clone())
            .collect();
        let mut expired = Vec::with_capacity(expired_keys.len());
        for key in expired_keys {
            if let Some(removed) = guard.grants.remove(&key) {
                let _ = removed.events_tx.send(GrantEvent::Expired);
                expired.push(removed.grant);
            }
        }
        expired
    }

    /// Returns all currently active (unexpired) grants, sweeping expired entries first.
    #[must_use]
    pub fn active_grants(&self, now: Instant) -> Vec<PtyGrant> {
        let _ = self.sweep_expired(now);
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.grants.values().map(|s| s.grant.clone()).collect()
    }

    /// Returns `(has_active_drive, has_active_watch)` for `OwO Mux` sidebar status derivation
    /// (`Watch` -> `needs_attention`, `Drive` -> `error`).
    #[must_use]
    pub fn active_mode_flags(&self, now: Instant) -> (bool, bool) {
        let _ = self.sweep_expired(now);
        let Ok(guard) = self.inner.lock() else {
            return (false, false);
        };
        let mut has_drive = false;
        let mut has_watch = false;
        for stored in guard.grants.values() {
            match stored.grant.mode {
                PtyMode::Drive => has_drive = true,
                PtyMode::Watch => has_watch = true,
            }
        }
        (has_drive, has_watch)
    }
}

fn validate_peer_id(raw: String) -> Result<String, PtyGrantError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PtyGrantError::EmptyPeerId);
    }
    Ok(trimmed.to_owned())
}

fn validate_ttl(ttl: Duration) -> Result<(), PtyGrantError> {
    if ttl.is_zero() || ttl > MAX_PTY_GRANT_TTL {
        return Err(PtyGrantError::InvalidTtl {
            ttl_secs: ttl.as_secs(),
        });
    }
    Ok(())
}

fn verify_and_consume_approval(
    guard: &mut GrantStoreInner,
    approval_id: ApprovalId,
    peer_id: &str,
    mux_session_id: NonZeroU64,
    mode: PtyMode,
) -> Result<(), PtyGrantError> {
    if guard.consumed_approvals.contains(&approval_id) {
        return Err(PtyGrantError::ApprovalReplay);
    }
    if let Some(binding) = guard.expected_bindings.get(&approval_id)
        && (binding.peer_id != peer_id
            || binding.mux_session_id != mux_session_id
            || binding.mode != mode)
    {
        return Err(PtyGrantError::ApprovalBindingMismatch);
    }
    guard.expected_bindings.remove(&approval_id);
    guard.consumed_approvals.insert(approval_id);
    Ok(())
}

fn sanitize_peer_label(label: Option<String>) -> Option<String> {
    let raw = label?;
    let clean: String = raw.chars().filter(|ch| !ch.is_control()).take(64).collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(n: u64) -> Result<NonZeroU64, &'static str> {
        NonZeroU64::new(n).ok_or("session_id must be non-zero")
    }

    fn apr(hex_suffix: &str) -> Result<ApprovalId, String> {
        ApprovalId::parse(&format!("apr_{hex_suffix}")).map_err(|e| e.to_string())
    }

    #[test]
    fn ttl_bounds_accept_3600s_and_reject_zero_or_3601s() -> Result<(), Box<dyn std::error::Error>>
    {
        let store = PtyGrantStore::new();
        let now = Instant::now();
        let session = sid(42)?;

        let err_zero = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: session,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(0),
                approval_id: apr("00000000000000000000000000000001")?,
                peer_label: None,
            },
            now,
        );
        assert!(matches!(err_zero, Err(PtyGrantError::InvalidTtl { .. })));

        let err_over = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: session,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(3601),
                approval_id: apr("00000000000000000000000000000002")?,
                peer_label: None,
            },
            now,
        );
        assert!(matches!(err_over, Err(PtyGrantError::InvalidTtl { .. })));

        let ok = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: session,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(3600),
                approval_id: apr("00000000000000000000000000000003")?,
                peer_label: Some("Alice".to_owned()),
            },
            now,
        )?;
        assert_eq!(ok.mode, PtyMode::Watch);
        assert_eq!(ok.mux_session_id, session);
        assert_eq!(ok.peer_label.as_deref(), Some("Alice"));
        Ok(())
    }

    #[test]
    fn approval_id_single_use_replay_and_binding_mismatch_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = PtyGrantStore::new();
        let now = Instant::now();
        let s1 = sid(1)?;
        let s2 = sid(2)?;

        // Invalid apr_ format rejected by ApprovalId::parse.
        assert!(ApprovalId::parse("apr_NOTHEX").is_err());
        assert!(ApprovalId::parse("apr_1234").is_err());

        // Registered binding mismatch rejected without consuming.
        let bound_id = apr("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?;
        store.register_approval_binding(
            bound_id,
            PtyApprovalBinding {
                peer_id: "peer-a".to_owned(),
                mux_session_id: s1,
                mode: PtyMode::Watch,
            },
        )?;
        let wrong_mode = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-a".to_owned(),
                mux_session_id: s1,
                mode: PtyMode::Drive,
                ttl: Duration::from_secs(60),
                approval_id: bound_id,
                peer_label: None,
            },
            now,
        );
        assert_eq!(wrong_mode, Err(PtyGrantError::ApprovalBindingMismatch));

        let wrong_peer = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-b".to_owned(),
                mux_session_id: s1,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(60),
                approval_id: bound_id,
                peer_label: None,
            },
            now,
        );
        assert_eq!(wrong_peer, Err(PtyGrantError::ApprovalBindingMismatch));

        // Matching issuance succeeds and atomically consumes approval_id.
        let _ = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-a".to_owned(),
                mux_session_id: s1,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(60),
                approval_id: bound_id,
                peer_label: None,
            },
            now,
        )?;

        // Replay against any session/peer fails closed.
        let replay = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-a".to_owned(),
                mux_session_id: s2,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(60),
                approval_id: bound_id,
                peer_label: None,
            },
            now,
        );
        assert_eq!(replay, Err(PtyGrantError::ApprovalReplay));
        Ok(())
    }

    #[test]
    fn watch_to_drive_elevation_requires_fresh_approval_and_notifies()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = PtyGrantStore::new();
        let now = Instant::now();
        let session = sid(7)?;
        let watch_apr = apr("11111111111111111111111111111111")?;
        let drive_apr = apr("22222222222222222222222222222222")?;

        let _ = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: session,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(60),
                approval_id: watch_apr,
                peer_label: None,
            },
            now,
        )?;

        let (_, mut rx) = store
            .lookup_and_subscribe("peer-1", session, now)
            .ok_or("expected active grant")?;

        // Reusing the watch approval_id for elevation must fail closed.
        assert_eq!(
            store.elevate_to_drive("peer-1", session, Duration::from_secs(120), watch_apr, now),
            Err(PtyGrantError::ApprovalReplay)
        );

        let elevated =
            store.elevate_to_drive("peer-1", session, Duration::from_secs(120), drive_apr, now)?;
        assert_eq!(elevated.mode, PtyMode::Drive);
        assert_eq!(elevated.approval_id, drive_apr);

        let ev = rx.try_recv()?;
        assert!(matches!(
            ev,
            GrantEvent::Elevated {
                mode: PtyMode::Drive,
                approval_id,
                ..
            } if approval_id == drive_apr
        ));
        Ok(())
    }

    #[test]
    fn expiry_sweep_and_revocations_work_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
        let store = PtyGrantStore::new();
        let now = Instant::now();
        let s1 = sid(10)?;
        let s2 = sid(20)?;

        let _ = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: s1,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(30),
                approval_id: apr("33333333333333333333333333333333")?,
                peer_label: None,
            },
            now,
        )?;
        let _ = store.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-2".to_owned(),
                mux_session_id: s2,
                mode: PtyMode::Drive,
                ttl: Duration::from_secs(300),
                approval_id: apr("44444444444444444444444444444444")?,
                peer_label: None,
            },
            now,
        )?;

        assert_eq!(store.active_mode_flags(now), (true, true));

        // Peer-1 expires at now + 31s; Peer-2 remains active.
        let expired = store.sweep_expired(now + Duration::from_secs(31));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].peer_id, "peer-1");
        assert!(
            store
                .lookup_active("peer-1", s1, now + Duration::from_secs(31))
                .is_none()
        );
        assert!(
            store
                .lookup_active("peer-2", s2, now + Duration::from_secs(31))
                .is_some()
        );
        assert_eq!(
            store.active_mode_flags(now + Duration::from_secs(31)),
            (true, false)
        );

        // Peer-scoped revocation on kick_peer removes Peer-2.
        let kicked = store.revoke_peer("peer-2", "peer_kicked");
        assert_eq!(kicked.len(), 1);
        assert!(
            store
                .lookup_active("peer-2", s2, now + Duration::from_secs(31))
                .is_none()
        );
        assert_eq!(
            store.active_mode_flags(now + Duration::from_secs(31)),
            (false, false)
        );
        Ok(())
    }
}
