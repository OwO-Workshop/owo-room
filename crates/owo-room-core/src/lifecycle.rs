//! Explicit room lifecycle state machine (`Idle | Starting | Active | Stopping`) with
//! validated transitions, bounded `max_peers` (`2..=5`), and `Zeroizing` secret hygiene.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::config::IngressMode;
use crate::token::{
    CapabilityToken, InvitePayload, InviteUrl, REDACTED, RoomId, TokenError, encode_invite_url,
    validate_https_origin,
};

/// Minimum permitted peers in a room session.
pub const MIN_ROOM_PEERS: u8 = 2;

/// Maximum permitted peers in a room session.
pub const MAX_ROOM_PEERS: u8 = 5;

/// Raw byte length of the per-session ephemeral secret.
pub const EPHEMERAL_SECRET_BYTES: usize = 32;

/// Explicit lifecycle state of an OwO Room session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomState {
    /// Zero active listeners, zero room secrets in memory.
    #[default]
    Idle,
    /// Ephemeral room secrets generated; listener bind in progress.
    Starting,
    /// Ephemeral guest listener bound and serving the active room.
    Active,
    /// Teardown in progress; disconnecting clients and releasing listener.
    Stopping,
}

impl fmt::Display for RoomState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Starting => f.write_str("starting"),
            Self::Active => f.write_str("active"),
            Self::Stopping => f.write_str("stopping"),
        }
    }
}

/// Typed fail-closed errors for room lifecycle transitions and configuration bounds.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LifecycleError {
    /// Attempted an invalid state machine transition.
    #[error("invalid room lifecycle transition: {from} -> {to}")]
    InvalidTransition { from: RoomState, to: RoomState },

    /// `max_peers` fell outside the allowed `2..=5` range.
    #[error("max_peers ({value}) out of allowed range {min}..={max}")]
    InvalidMaxPeers { value: u8, min: u8, max: u8 },

    /// Underlying token or origin validation failure.
    #[error(transparent)]
    Token(#[from] TokenError),
}

/// Validates whether a transition `from -> to` is permitted by the room state machine.
pub const fn validate_transition(from: RoomState, to: RoomState) -> Result<(), LifecycleError> {
    match (from, to) {
        (RoomState::Idle, RoomState::Starting)
        | (RoomState::Starting, RoomState::Active)
        | (RoomState::Starting, RoomState::Idle)
        | (RoomState::Active, RoomState::Stopping)
        | (RoomState::Stopping, RoomState::Idle) => Ok(()),
        _ => Err(LifecycleError::InvalidTransition { from, to }),
    }
}

/// Validates `max_peers` against the `2..=5` bound.
pub const fn validate_max_peers(max_peers: u8) -> Result<u8, LifecycleError> {
    if max_peers < MIN_ROOM_PEERS || max_peers > MAX_ROOM_PEERS {
        return Err(LifecycleError::InvalidMaxPeers {
            value: max_peers,
            min: MIN_ROOM_PEERS,
            max: MAX_ROOM_PEERS,
        });
    }
    Ok(max_peers)
}

/// Ephemeral room secrets held strictly in `Zeroizing` wrappers so all secret bytes are
/// wiped from RAM on `Stopping -> Idle`, `Starting -> Idle`, or drop.
#[derive(Clone)]
pub struct RoomSecrets {
    room_id: RoomId,
    capability_token: CapabilityToken,
    ephemeral_secret: Zeroizing<[u8; EPHEMERAL_SECRET_BYTES]>,
}

impl RoomSecrets {
    /// Generates fresh cryptographic secrets from the OS CSPRNG.
    pub fn generate() -> Result<Self, TokenError> {
        let room_id = RoomId::generate()?;
        let capability_token = CapabilityToken::generate()?;
        let mut ephemeral_secret = Zeroizing::new([0u8; EPHEMERAL_SECRET_BYTES]);
        getrandom::fill(ephemeral_secret.as_mut())
            .map_err(|e| TokenError::RandomSource(e.to_string()))?;
        Ok(Self {
            room_id,
            capability_token,
            ephemeral_secret,
        })
    }

    /// Returns the active 128-bit [`RoomId`].
    #[must_use]
    pub const fn room_id(&self) -> RoomId {
        self.room_id
    }

    /// Returns a reference to the 256-bit [`CapabilityToken`].
    #[must_use]
    pub const fn capability_token(&self) -> &CapabilityToken {
        &self.capability_token
    }

    /// Returns the 256-bit ephemeral session secret bytes.
    #[must_use]
    pub fn ephemeral_secret(&self) -> &[u8; EPHEMERAL_SECRET_BYTES] {
        &self.ephemeral_secret
    }
}

impl fmt::Debug for RoomSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoomSecrets")
            .field("room_id", &self.room_id)
            .field("capability_token", &REDACTED)
            .field("ephemeral_secret", &REDACTED)
            .finish()
    }
}

/// Active (or starting) room session parameters paired with `Zeroizing` secrets.
#[derive(Debug, Clone)]
pub struct ActiveRoomSession {
    secrets: RoomSecrets,
    max_peers: u8,
    ingress_mode: IngressMode,
    expected_origin: String,
}

impl ActiveRoomSession {
    /// Returns the room's cryptographic secrets.
    #[must_use]
    pub const fn secrets(&self) -> &RoomSecrets {
        &self.secrets
    }

    /// Returns the active [`RoomId`].
    #[must_use]
    pub const fn room_id(&self) -> RoomId {
        self.secrets.room_id()
    }

    /// Returns the configured peer cap (`2..=5`).
    #[must_use]
    pub const fn max_peers(&self) -> u8 {
        self.max_peers
    }

    /// Returns the session's [`IngressMode`].
    #[must_use]
    pub const fn ingress_mode(&self) -> IngressMode {
        self.ingress_mode
    }

    /// Returns the expected `https://` WebSocket/SPA origin for CSWSH validation.
    #[must_use]
    pub fn expected_origin(&self) -> &str {
        &self.expected_origin
    }

    /// Builds the fragment-only universal join link (`https://owoworkshop.dev/room/<id>#<payload>`).
    pub fn invite_url(&self) -> Result<InviteUrl, TokenError> {
        let payload = InvitePayload::new(
            self.expected_origin.clone(),
            self.secrets.capability_token().clone(),
        )?;
        encode_invite_url(&self.secrets.room_id(), &payload)
    }
}

/// OwO Room lifecycle state machine guaranteeing valid state transitions and immediate
/// secret zeroization when returning to [`RoomState::Idle`].
#[derive(Debug, Default)]
pub struct RoomLifecycle {
    state: RoomState,
    session: Option<ActiveRoomSession>,
}

impl RoomLifecycle {
    /// Creates a new lifecycle controller in [`RoomState::Idle`] with zero secrets.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: RoomState::Idle,
            session: None,
        }
    }

    /// Returns the current [`RoomState`].
    #[must_use]
    pub const fn state(&self) -> RoomState {
        self.state
    }

    /// Returns the current session when in `Starting`, `Active`, or `Stopping`; `None` in `Idle`.
    #[must_use]
    pub const fn session(&self) -> Option<&ActiveRoomSession> {
        self.session.as_ref()
    }

    /// Transitions `Idle -> Starting`, validating `max_peers` (`2..=5`) and `expected_origin`
    /// and generating fresh OS CSPRNG room secrets.
    pub fn begin_start(
        &mut self,
        max_peers: u8,
        ingress_mode: IngressMode,
        expected_origin: impl Into<String>,
    ) -> Result<&ActiveRoomSession, LifecycleError> {
        validate_transition(self.state, RoomState::Starting)?;
        let max_peers = validate_max_peers(max_peers)?;
        let expected_origin = expected_origin.into();
        validate_https_origin(&expected_origin)?;

        let secrets = RoomSecrets::generate()?;
        self.state = RoomState::Starting;
        Ok(self.session.insert(ActiveRoomSession {
            secrets,
            max_peers,
            ingress_mode,
            expected_origin,
        }))
    }

    /// Transitions `Starting -> Active` once the ephemeral listener is bound.
    pub fn finish_start(&mut self) -> Result<&ActiveRoomSession, LifecycleError> {
        validate_transition(self.state, RoomState::Active)?;
        self.state = RoomState::Active;
        self.session
            .as_ref()
            .ok_or(LifecycleError::InvalidTransition {
                from: RoomState::Starting,
                to: RoomState::Active,
            })
    }

    /// Rolls back `Starting -> Idle` (e.g. on bind failure), dropping and zeroizing all secrets.
    pub fn abort_start(&mut self) -> Result<(), LifecycleError> {
        if self.state != RoomState::Starting {
            return Err(LifecycleError::InvalidTransition {
                from: self.state,
                to: RoomState::Idle,
            });
        }
        self.session = None;
        self.state = RoomState::Idle;
        Ok(())
    }

    /// Transitions `Active -> Stopping` to begin teardown.
    pub fn begin_stop(&mut self) -> Result<(), LifecycleError> {
        validate_transition(self.state, RoomState::Stopping)?;
        self.state = RoomState::Stopping;
        Ok(())
    }

    /// Transitions `Stopping -> Idle`, dropping and zeroizing all room secrets.
    pub fn finish_stop(&mut self) -> Result<(), LifecycleError> {
        if self.state != RoomState::Stopping {
            return Err(LifecycleError::InvalidTransition {
                from: self.state,
                to: RoomState::Idle,
            });
        }
        self.session = None;
        self.state = RoomState::Idle;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroize;

    #[test]
    fn full_transition_matrix_enforces_valid_edges_only() {
        let all = [
            RoomState::Idle,
            RoomState::Starting,
            RoomState::Active,
            RoomState::Stopping,
        ];
        for from in all {
            for to in all {
                let expected_ok = matches!(
                    (from, to),
                    (RoomState::Idle, RoomState::Starting)
                        | (RoomState::Starting, RoomState::Active)
                        | (RoomState::Starting, RoomState::Idle)
                        | (RoomState::Active, RoomState::Stopping)
                        | (RoomState::Stopping, RoomState::Idle)
                );
                let result = validate_transition(from, to);
                assert_eq!(
                    result.is_ok(),
                    expected_ok,
                    "transition {from} -> {to} expected ok={expected_ok}"
                );
            }
        }
    }

    #[test]
    fn max_peers_boundary_checks() {
        assert_eq!(
            validate_max_peers(1),
            Err(LifecycleError::InvalidMaxPeers {
                value: 1,
                min: 2,
                max: 5,
            })
        );
        assert_eq!(validate_max_peers(2), Ok(2));
        assert_eq!(validate_max_peers(5), Ok(5));
        assert_eq!(
            validate_max_peers(6),
            Err(LifecycleError::InvalidMaxPeers {
                value: 6,
                min: 2,
                max: 5,
            })
        );
    }

    #[test]
    fn lifecycle_happy_path_and_rollback_wipe_secrets() -> Result<(), LifecycleError> {
        let mut lc = RoomLifecycle::new();
        assert_eq!(lc.state(), RoomState::Idle);
        assert!(lc.session().is_none());

        // Invalid from Idle
        assert!(lc.finish_start().is_err());
        assert!(lc.begin_stop().is_err());
        assert!(lc.finish_stop().is_err());

        // Rollback path: Idle -> Starting -> Idle (finish_stop must be rejected from Starting)
        let _ = lc.begin_start(2, IngressMode::Serve, "https://room.tail1234.ts.net")?;
        assert_eq!(lc.state(), RoomState::Starting);
        assert!(lc.session().is_some());
        assert!(lc.begin_stop().is_err());
        assert!(lc.finish_stop().is_err());
        lc.abort_start()?;
        assert_eq!(lc.state(), RoomState::Idle);
        assert!(lc.session().is_none());

        // Happy path: Idle -> Starting -> Active -> Stopping -> Idle
        let _ = lc.begin_start(5, IngressMode::Funnel, "https://room.tail1234.ts.net")?;
        let active = lc.finish_start()?;
        assert_eq!(active.max_peers(), 5);
        assert_eq!(active.ingress_mode(), IngressMode::Funnel);
        let invite = active.invite_url()?;
        assert!(
            invite
                .expose_secret()
                .starts_with("https://owoworkshop.dev/room/")
        );

        // Redaction check on RoomSecrets Debug
        let dbg = format!("{:?}", active.secrets());
        assert!(dbg.contains("[REDACTED]"));

        assert!(
            lc.begin_start(3, IngressMode::Serve, "https://a.example")
                .is_err()
        );
        lc.begin_stop()?;
        assert_eq!(lc.state(), RoomState::Stopping);
        assert!(lc.finish_start().is_err());
        assert!(lc.abort_start().is_err());
        lc.finish_stop()?;
        assert_eq!(lc.state(), RoomState::Idle);
        assert!(lc.session().is_none());
        Ok(())
    }

    #[test]
    fn zeroizing_buffer_wipes_bytes_on_zeroize() {
        let mut buf = Zeroizing::new([0xA5u8; EPHEMERAL_SECRET_BYTES]);
        assert!(buf.iter().all(|&b| b == 0xA5));
        buf.zeroize();
        assert!(buf.iter().all(|&b| b == 0));
    }
}
