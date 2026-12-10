//! Unified Pillar 5 Micro-Approval Card store (`AdmitApprovalStore`) shared across
//! `owo-room-server` and `owo-roomd` (`#5` and `#6` — zero duplicate approval stores).
//!
//! Enforces:
//! - `apr_<32 lowercase hex>` 128-bit CSPRNG approval IDs.
//! - Domain-separated BLAKE3 binding to the exact action and request payload.
//! - `120s` default TTL and atomic single-use consumption (`Pending -> Approved | Denied | Expired`).
//! - Guest client IP and sanitized `User-Agent` metadata per PDD §6.
//! - Staging via `owo-ctl` when available with an atomic `0600` (`O_NOFOLLOW`) JSON file fallback.

use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroizing;

use crate::paths::{PathError, ensure_dir_0700, open_dir_nofollow, path_to_cstring};
use crate::peer::{DisplayName, PeerId, decode_lower_hex_nibble, hex_nibble, sanitize_user_agent};
use crate::token::RoomId;

/// Prefix for canonical Pillar 5 Micro-Approval Card identifiers (`apr_<32 lowercase hex>`).
pub const APPROVAL_ID_PREFIX: &str = "apr_";

/// Raw byte length of an [`ApprovalId`] (128 bits = 32 hex characters).
pub const APPROVAL_ID_BYTES: usize = 16;

/// Raw byte length of a single-use in-memory [`ApprovalToken`] (256 bits = 64 hex characters).
pub const APPROVAL_TOKEN_BYTES: usize = 32;

/// Default Pillar 5 Micro-Approval Card TTL (`120s`).
pub const DEFAULT_APPROVAL_TTL: Duration = Duration::from_secs(120);

/// Canonical Pillar 5 action identifier for admitting a knocking guest peer.
pub const ACTION_ADMIT_PEER: &str = "owo_room_admit_peer";

/// Domain separator for BLAKE3 approval payload binding.
const BLAKE3_APPROVAL_DOMAIN: &[u8] = b"owo-room.pillar5.approval.v1\0";

static APPROVAL_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Typed fail-closed errors for Pillar 5 approval card creation, staging, and consumption.
#[derive(Debug, Error)]
pub enum ApprovalError {
    /// OS CSPRNG failed to produce random bytes.
    #[error("OS CSPRNG error: {0}")]
    RandomSource(String),

    /// Approval ID string did not match `apr_<32 lowercase hex>`.
    #[error("invalid approval_id format (expected apr_<32 lowercase hex>)")]
    InvalidApprovalId,

    /// Approval card does not exist in the store.
    #[error("approval card not found")]
    NotFound,

    /// Approval card was already consumed (`approved` or `denied`).
    #[error("approval card already consumed in state `{state}`")]
    AlreadyConsumed { state: ApprovalCardState },

    /// Approval card TTL (`120s`) has elapsed.
    #[error("approval card expired")]
    Expired,

    /// Supplied action or payload did not match the card's BLAKE3 digest.
    #[error("approval payload BLAKE3 mismatch")]
    PayloadMismatch,

    /// Single-use approval token string did not match 64 lowercase hex characters.
    #[error("invalid approval_token format (expected 64 lowercase hex characters)")]
    InvalidApprovalToken,

    /// Supplied single-use approval token did not match the in-memory token for this card.
    #[error("approval_token mismatch")]
    TokenMismatch,

    /// Single-use approval token was already consumed.
    #[error("approval_token was already consumed")]
    TokenAlreadyUsed,

    /// Approval card has not been confirmed by a human (`state` is not `approved`).
    #[error("approval card is not approved (state `{state}`)")]
    NotApproved { state: ApprovalCardState },

    /// Anti-self-approval violation: requesting agent/caller attempted to confirm its own card.
    #[error("anti-self-approval: requesting agent/caller cannot confirm its own approval card")]
    SelfApprovalRejected,

    /// Actor/requester identity string was empty or whitespace-only.
    #[error("actor identity must not be empty")]
    EmptyActorIdentity,

    /// JSON serialization failed.
    #[error("failed to serialize approval card: {0}")]
    Serialize(#[from] serde_json::Error),

    /// Path hardening failure on standalone JSON fallback.
    #[error(transparent)]
    Path(#[from] PathError),

    /// Primary `owo-ctl` stager is unavailable (triggers standalone JSON fallback).
    #[error("owo-ctl approval stager unavailable: {0}")]
    CtlUnavailable(String),

    /// Underlying I/O error writing the standalone `0600` JSON fallback file.
    #[error("approval store I/O error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Cryptographically random Pillar 5 approval card ID formatted as `apr_<32 lowercase hex>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ApprovalId([u8; APPROVAL_ID_BYTES]);

impl ApprovalId {
    /// Generates a fresh 128-bit `ApprovalId` (`apr_<32 lowercase hex>`) from the OS CSPRNG.
    pub fn generate() -> Result<Self, ApprovalError> {
        let mut bytes = [0u8; APPROVAL_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| ApprovalError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Encodes this `ApprovalId` as `apr_<32 lowercase hex>`.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(APPROVAL_ID_PREFIX.len() + APPROVAL_ID_BYTES * 2);
        out.push_str(APPROVAL_ID_PREFIX);
        for b in self.0 {
            out.push(hex_nibble(b >> 4));
            out.push(hex_nibble(b & 0x0f));
        }
        out
    }

    /// Parses an `ApprovalId` strictly from `apr_<32 lowercase hex>`.
    pub fn parse(encoded: &str) -> Result<Self, ApprovalError> {
        let Some(hex) = encoded.strip_prefix(APPROVAL_ID_PREFIX) else {
            return Err(ApprovalError::InvalidApprovalId);
        };
        if hex.len() != APPROVAL_ID_BYTES * 2 {
            return Err(ApprovalError::InvalidApprovalId);
        }
        let mut bytes = [0u8; APPROVAL_ID_BYTES];
        let raw = hex.as_bytes();
        for (idx, slot) in bytes.iter_mut().enumerate() {
            let hi =
                decode_lower_hex_nibble(raw[idx * 2]).ok_or(ApprovalError::InvalidApprovalId)?;
            let lo = decode_lower_hex_nibble(raw[idx * 2 + 1])
                .ok_or(ApprovalError::InvalidApprovalId)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl fmt::Debug for ApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ApprovalId").field(&self.encode()).finish()
    }
}

impl Serialize for ApprovalId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for ApprovalId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Lifecycle state of a single-use Pillar 5 Micro-Approval Card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalCardState {
    Pending,
    Approved,
    Denied,
    Expired,
}

impl fmt::Display for ApprovalCardState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("pending"),
            Self::Approved => f.write_str("approved"),
            Self::Denied => f.write_str("denied"),
            Self::Expired => f.write_str("expired"),
        }
    }
}

/// Metadata attached to a Pillar 5 Micro-Approval Card (includes guest IP and sanitized
/// `User-Agent` per PDD §6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalCardMetadata {
    /// Guest client IP address (direct peer IP or trusted loopback proxy IP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ip: Option<IpAddr>,
    /// Sanitized HTTP `User-Agent` header (control/bidi chars stripped, bounded length).
    pub user_agent: String,
    /// Server-assigned `PeerId` when the card governs peer admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<PeerId>,
    /// Sanitized guest display name when the card governs peer admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Serializable Pillar 5 Micro-Approval Card record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalCard {
    pub approval_id: ApprovalId,
    pub action: String,
    pub payload_blake3: String,
    pub state: ApprovalCardState,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub metadata: ApprovalCardMetadata,
}

/// Canonical payload bound by BLAKE3 for [`ACTION_ADMIT_PEER`] approval cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmitPeerPayload {
    pub room_id: String,
    pub peer_id: PeerId,
    pub display_name: String,
    pub client_ip: IpAddr,
}

impl AdmitPeerPayload {
    /// Builds the canonical payload for an `admit_peer` request.
    #[must_use]
    pub fn new(
        room_id: RoomId,
        peer_id: PeerId,
        display_name: &DisplayName,
        client_ip: IpAddr,
    ) -> Self {
        Self {
            room_id: room_id.encode(),
            peer_id,
            display_name: display_name.as_str().to_owned(),
            client_ip,
        }
    }

    /// Serializes this payload deterministically for BLAKE3 binding.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, ApprovalError> {
        Ok(serde_json::to_vec(self)?)
    }
}

/// Cryptographically random 256-bit single-use approval token kept strictly in memory.
///
/// Never implements `Serialize` or `Display` and redacts itself in `Debug` so the raw token
/// is never written to `apr_<hex>.json`, disk, or logs. Zeroized automatically on drop.
pub struct ApprovalToken(Zeroizing<[u8; APPROVAL_TOKEN_BYTES]>);

impl ApprovalToken {
    /// Generates a fresh 256-bit single-use token from the OS CSPRNG.
    pub fn generate() -> Result<Self, ApprovalError> {
        let mut bytes = Zeroizing::new([0u8; APPROVAL_TOKEN_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(|e| ApprovalError::RandomSource(e.to_string()))?;
        Ok(Self(bytes))
    }

    /// Parses a 256-bit token strictly from 64 lowercase hex characters.
    pub fn parse(encoded: &str) -> Result<Self, ApprovalError> {
        if encoded.len() != APPROVAL_TOKEN_BYTES * 2 {
            return Err(ApprovalError::InvalidApprovalToken);
        }
        let mut bytes = Zeroizing::new([0u8; APPROVAL_TOKEN_BYTES]);
        let raw = encoded.as_bytes();
        for (idx, slot) in bytes.iter_mut().enumerate() {
            let hi =
                decode_lower_hex_nibble(raw[idx * 2]).ok_or(ApprovalError::InvalidApprovalToken)?;
            let lo = decode_lower_hex_nibble(raw[idx * 2 + 1])
                .ok_or(ApprovalError::InvalidApprovalToken)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }

    /// Encodes this token as a `Zeroizing<String>` of 64 lowercase hex characters.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<String> {
        let mut out = String::with_capacity(APPROVAL_TOKEN_BYTES * 2);
        for b in self.0.iter() {
            out.push(hex_nibble(b >> 4));
            out.push(hex_nibble(b & 0x0f));
        }
        Zeroizing::new(out)
    }

    /// Constant-time equality comparison against another [`ApprovalToken`].
    #[must_use]
    pub fn ct_eq_token(&self, other: &Self) -> bool {
        bool::from(self.0.as_slice().ct_eq(other.0.as_slice()))
    }

    fn clone_secret(&self) -> Self {
        Self(Zeroizing::new(*self.0))
    }
}

impl fmt::Debug for ApprovalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApprovalToken([REDACTED])")
    }
}

/// Deterministically serializes a JSON value with recursively sorted object keys so BLAKE3
/// request binding is invariant to key ordering while rejecting any value or key mutation.
pub fn canonicalize_json(value: &serde_json::Value) -> Result<Vec<u8>, ApprovalError> {
    fn canonicalize_value(val: &serde_json::Value) -> serde_json::Value {
        match val {
            serde_json::Value::Object(map) => {
                let sorted: BTreeMap<&str, serde_json::Value> = map
                    .iter()
                    .map(|(k, v)| (k.as_str(), canonicalize_value(v)))
                    .collect();
                let mut out = serde_json::Map::with_capacity(sorted.len());
                for (k, v) in sorted {
                    out.insert(k.to_owned(), v);
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(canonicalize_value).collect())
            }
            other => other.clone(),
        }
    }

    let normalized = canonicalize_value(value);
    Ok(serde_json::to_vec(&normalized)?)
}

/// Computes the domain-separated BLAKE3 digest binding `action` and `payload`.
#[must_use]
pub fn compute_payload_digest(action: &str, payload: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(BLAKE3_APPROVAL_DOMAIN);
    hasher.update(&(action.len() as u64).to_le_bytes());
    hasher.update(action.as_bytes());
    hasher.update(&(payload.len() as u64).to_le_bytes());
    hasher.update(payload);
    *hasher.finalize().as_bytes()
}

fn encode_hex_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0x0f));
    }
    out
}

/// Staging transport for Pillar 5 Micro-Approval Cards (`owo-ctl` primary with `0600` JSON fallback).
pub trait ApprovalStager: Send + Sync {
    /// Stages a newly created pending approval card.
    fn stage_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError>;

    /// Updates a card after state transition (`approved`, `denied`, or `expired`).
    fn update_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError>;
}

/// In-memory no-op stager (used when no disk/socket stager is configured).
#[derive(Debug, Default)]
pub struct InMemoryApprovalStager;

impl ApprovalStager for InMemoryApprovalStager {
    fn stage_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
        Ok(())
    }

    fn update_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
        Ok(())
    }
}

/// Standalone fallback stager that atomically persists each Pillar 5 Micro-Approval Card
/// as `<dir>/<approval_id>.json` with strict `0600` permissions and `O_NOFOLLOW` symlink checks.
#[derive(Debug, Clone)]
pub struct StandaloneFileStager {
    dir: PathBuf,
}

impl StandaloneFileStager {
    /// Creates a new standalone `0600` JSON file stager rooted at `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Returns the directory where standalone `0600` JSON approval cards are stored.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the expected JSON file path for `id`.
    #[must_use]
    pub fn card_path(&self, id: ApprovalId) -> PathBuf {
        self.dir.join(format!("{}.json", id.encode()))
    }

    fn write_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError> {
        ensure_dir_0700(&self.dir)?;
        let path = self.card_path(card.approval_id);
        let bytes = serde_json::to_vec_pretty(card)?;
        write_bytes_atomic_0600(&path, &bytes)
    }
}

impl ApprovalStager for StandaloneFileStager {
    fn stage_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError> {
        self.write_card(card)
    }

    fn update_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError> {
        self.write_card(card)
    }
}

/// Composite stager that attempts `owo-ctl` first when available and automatically falls back
/// to [`StandaloneFileStager`] (`0600` atomic JSON) when `owo-ctl` is unavailable.
pub struct OwoCtlOrFileStager {
    ctl: Option<Box<dyn ApprovalStager>>,
    fallback: StandaloneFileStager,
}

impl OwoCtlOrFileStager {
    /// Creates a composite stager with an optional `owo-ctl` transport and a mandatory
    /// `0600` standalone JSON fallback directory.
    #[must_use]
    pub fn new(ctl: Option<Box<dyn ApprovalStager>>, fallback_dir: impl Into<PathBuf>) -> Self {
        Self {
            ctl,
            fallback: StandaloneFileStager::new(fallback_dir),
        }
    }

    /// Returns the standalone JSON fallback stager.
    #[must_use]
    pub fn fallback(&self) -> &StandaloneFileStager {
        &self.fallback
    }
}

impl ApprovalStager for OwoCtlOrFileStager {
    fn stage_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError> {
        if let Some(ctl) = &self.ctl {
            match ctl.stage_card(card) {
                Ok(()) => return Ok(()),
                Err(ApprovalError::CtlUnavailable(_)) => {}
                Err(other) => return Err(other),
            }
        }
        self.fallback.stage_card(card)
    }

    fn update_card(&self, card: &ApprovalCard) -> Result<(), ApprovalError> {
        if let Some(ctl) = &self.ctl {
            match ctl.update_card(card) {
                Ok(()) => return Ok(()),
                Err(ApprovalError::CtlUnavailable(_)) => {}
                Err(other) => return Err(other),
            }
        }
        self.fallback.update_card(card)
    }
}

struct StoredApproval {
    card: ApprovalCard,
    digest: [u8; 32],
    expires_at: Instant,
    requester_id: Option<String>,
    single_use_token: Option<ApprovalToken>,
    token_consumed: bool,
}

/// Unified single-use BLAKE3-bound Pillar 5 Micro-Approval Card store shared by
/// `owo-room-server` (`#5`) and `owo-roomd` (`#6`).
pub struct AdmitApprovalStore {
    ttl: Duration,
    stager: Box<dyn ApprovalStager>,
    cards: HashMap<ApprovalId, StoredApproval>,
}

impl AdmitApprovalStore {
    /// Creates an in-memory approval store with the default `120s` TTL.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ttl: DEFAULT_APPROVAL_TTL,
            stager: Box::new(InMemoryApprovalStager),
            cards: HashMap::new(),
        }
    }

    /// Creates an approval store backed by an `owo-ctl` / `0600` JSON fallback stager.
    #[must_use]
    pub fn with_stager(ttl: Duration, stager: Box<dyn ApprovalStager>) -> Self {
        Self {
            ttl,
            stager,
            cards: HashMap::new(),
        }
    }

    /// Creates an approval store with the default `120s` TTL and a `0600` standalone JSON
    /// fallback directory (used when `owo-ctl` is absent).
    #[must_use]
    pub fn with_fallback_dir(dir: impl Into<PathBuf>) -> Self {
        Self::with_stager(
            DEFAULT_APPROVAL_TTL,
            Box::new(StandaloneFileStager::new(dir)),
        )
    }

    /// Returns the configured card TTL (default `120s`).
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Stages a generic BLAKE3-bound single-use Pillar 5 Micro-Approval Card.
    pub fn stage(
        &mut self,
        action: impl Into<String>,
        payload: &[u8],
        metadata: ApprovalCardMetadata,
        now: Instant,
    ) -> Result<ApprovalCard, ApprovalError> {
        let action = action.into();
        let approval_id = ApprovalId::generate()?;
        let digest = compute_payload_digest(&action, payload);

        let created_at_unix_ms = current_unix_ms();
        let ttl_ms = u64::try_from(self.ttl.as_millis()).unwrap_or(u64::MAX);
        let expires_at_unix_ms = created_at_unix_ms.saturating_add(ttl_ms);

        let card = ApprovalCard {
            approval_id,
            action,
            payload_blake3: encode_hex_32(&digest),
            state: ApprovalCardState::Pending,
            created_at_unix_ms,
            expires_at_unix_ms,
            metadata,
        };

        self.stager.stage_card(&card)?;
        self.cards.insert(
            approval_id,
            StoredApproval {
                card: card.clone(),
                digest,
                expires_at: now + self.ttl,
                requester_id: None,
                single_use_token: None,
                token_consumed: false,
            },
        );
        Ok(card)
    }

    /// Stages a generic BLAKE3-bound Pillar 5 Micro-Approval Card attributed to `requester_id`
    /// so anti-self-approval can reject confirmation by the same caller/agent.
    pub fn stage_request(
        &mut self,
        action: impl Into<String>,
        canonical_payload: &[u8],
        requester_id: impl Into<String>,
        metadata: ApprovalCardMetadata,
        now: Instant,
    ) -> Result<ApprovalCard, ApprovalError> {
        let requester_raw = requester_id.into();
        let requester = requester_raw.trim().to_owned();
        if requester.is_empty() {
            return Err(ApprovalError::EmptyActorIdentity);
        }
        let card = self.stage(action, canonical_payload, metadata, now)?;
        if let Some(entry) = self.cards.get_mut(&card.approval_id) {
            entry.requester_id = Some(requester);
        }
        Ok(card)
    }

    /// Confirms a pending Pillar 5 Micro-Approval Card on behalf of a human actor, enforcing
    /// anti-self-approval and minting a 256-bit single-use [`ApprovalToken`] held strictly in
    /// memory (never written to disk or `apr_<hex>.json`).
    pub fn confirm_approval(
        &mut self,
        id: ApprovalId,
        confirmer_id: &str,
        is_human: bool,
        now: Instant,
    ) -> Result<(ApprovalCard, ApprovalToken), ApprovalError> {
        let confirmer = confirmer_id.trim();
        if confirmer.is_empty() {
            return Err(ApprovalError::EmptyActorIdentity);
        }
        if !is_human {
            return Err(ApprovalError::SelfApprovalRejected);
        }

        let next = {
            let entry = self.check_pending_mut(id, now)?;
            if entry.requester_id.as_deref() == Some(confirmer) {
                return Err(ApprovalError::SelfApprovalRejected);
            }
            let mut next = entry.card.clone();
            next.state = ApprovalCardState::Approved;
            next
        };

        let token = ApprovalToken::generate()?;
        // Persist state transition without ever serializing the 256-bit token.
        self.stager.update_card(&next)?;
        if let Some(entry) = self.cards.get_mut(&id) {
            entry.card = next.clone();
            entry.single_use_token = Some(token.clone_secret());
            entry.token_consumed = false;
        }
        Ok((next, token))
    }

    /// Verifies and atomically consumes a single-use 256-bit [`ApprovalToken`] bound via BLAKE3
    /// to `(action, canonical_payload)`.
    ///
    /// Rejects replays, parameter mutations, expired cards, unapproved cards, and wrong tokens,
    /// zeroizing the in-memory token immediately upon consumption.
    pub fn consume_token(
        &mut self,
        id: ApprovalId,
        token: &ApprovalToken,
        action: &str,
        canonical_payload: &[u8],
        now: Instant,
    ) -> Result<ApprovalCard, ApprovalError> {
        let candidate_digest = compute_payload_digest(action, canonical_payload);
        let Some(entry) = self.cards.get_mut(&id) else {
            return Err(ApprovalError::NotFound);
        };
        if entry.token_consumed {
            return Err(ApprovalError::TokenAlreadyUsed);
        }
        if entry.card.state == ApprovalCardState::Expired {
            return Err(ApprovalError::Expired);
        }
        if entry.card.state != ApprovalCardState::Approved {
            return Err(ApprovalError::NotApproved {
                state: entry.card.state,
            });
        }
        if now >= entry.expires_at {
            entry.card.state = ApprovalCardState::Expired;
            entry.single_use_token = None;
            let _ = self.stager.update_card(&entry.card);
            return Err(ApprovalError::Expired);
        }
        let Some(stored_token) = entry.single_use_token.as_ref() else {
            return Err(ApprovalError::TokenAlreadyUsed);
        };
        if !stored_token.ct_eq_token(token) {
            return Err(ApprovalError::TokenMismatch);
        }
        if !bool::from(entry.digest.ct_eq(&candidate_digest)) {
            return Err(ApprovalError::PayloadMismatch);
        }

        // Single-use consumption: drop and zeroize the in-memory token immediately.
        entry.token_consumed = true;
        entry.single_use_token = None;
        Ok(entry.card.clone())
    }

    /// Lists all staged approval cards sorted deterministically by creation timestamp and ID.
    #[must_use]
    pub fn list(&self) -> Vec<ApprovalCard> {
        let mut cards: Vec<ApprovalCard> = self.cards.values().map(|e| e.card.clone()).collect();
        cards.sort_by(|a, b| {
            a.created_at_unix_ms
                .cmp(&b.created_at_unix_ms)
                .then_with(|| a.approval_id.encode().cmp(&b.approval_id.encode()))
        });
        cards
    }

    /// Stages a Pillar 5 `admit_peer` Micro-Approval Card containing guest client IP and
    /// sanitized `User-Agent` metadata (per PDD §6).
    pub fn stage_admit_peer(
        &mut self,
        room_id: RoomId,
        peer_id: PeerId,
        display_name: &DisplayName,
        client_ip: IpAddr,
        raw_user_agent: Option<&str>,
        now: Instant,
    ) -> Result<ApprovalCard, ApprovalError> {
        let payload = AdmitPeerPayload::new(room_id, peer_id, display_name, client_ip);
        let payload_bytes = payload.to_canonical_bytes()?;
        let metadata = ApprovalCardMetadata {
            client_ip: Some(client_ip),
            user_agent: sanitize_user_agent(raw_user_agent),
            peer_id: Some(peer_id),
            display_name: Some(display_name.as_str().to_owned()),
        };
        self.stage(ACTION_ADMIT_PEER, &payload_bytes, metadata, now)
    }

    fn check_pending_mut(
        &mut self,
        id: ApprovalId,
        now: Instant,
    ) -> Result<&mut StoredApproval, ApprovalError> {
        let Some(entry) = self.cards.get_mut(&id) else {
            return Err(ApprovalError::NotFound);
        };
        if entry.card.state == ApprovalCardState::Expired {
            return Err(ApprovalError::Expired);
        }
        if entry.card.state != ApprovalCardState::Pending {
            return Err(ApprovalError::AlreadyConsumed {
                state: entry.card.state,
            });
        }
        if now >= entry.expires_at {
            entry.card.state = ApprovalCardState::Expired;
            let _ = self.stager.update_card(&entry.card);
            return Err(ApprovalError::Expired);
        }
        Ok(entry)
    }

    /// Atomically verifies the BLAKE3 payload binding and TTL, consuming the card as `Approved`.
    ///
    /// Replays, expired cards, and tampered payloads all fail closed. If the backing stager
    /// fails to persist the transition, the in-memory card remains `Pending`.
    pub fn approve(
        &mut self,
        id: ApprovalId,
        action: &str,
        payload: &[u8],
        now: Instant,
    ) -> Result<ApprovalCard, ApprovalError> {
        let candidate_digest = compute_payload_digest(action, payload);
        let next = {
            let entry = self.check_pending_mut(id, now)?;
            if !bool::from(entry.digest.ct_eq(&candidate_digest)) {
                return Err(ApprovalError::PayloadMismatch);
            }
            let mut next = entry.card.clone();
            next.state = ApprovalCardState::Approved;
            next
        };

        self.stager.update_card(&next)?;
        if let Some(entry) = self.cards.get_mut(&id) {
            entry.card = next.clone();
        }
        Ok(next)
    }

    /// Atomically consumes a pending card as `Denied`.
    ///
    /// If the backing stager fails to persist the transition, the in-memory card remains `Pending`.
    pub fn deny(&mut self, id: ApprovalId, now: Instant) -> Result<ApprovalCard, ApprovalError> {
        let next = {
            let entry = self.check_pending_mut(id, now)?;
            let mut next = entry.card.clone();
            next.state = ApprovalCardState::Denied;
            next
        };

        self.stager.update_card(&next)?;
        if let Some(entry) = self.cards.get_mut(&id) {
            entry.card = next.clone();
        }
        Ok(next)
    }

    /// Transitions all pending cards whose TTL has elapsed to `Expired` and zeroizes any
    /// unconsumed in-memory tokens on expired `Approved` cards.
    pub fn expire_stale(&mut self, now: Instant) -> Vec<ApprovalCard> {
        let mut expired = Vec::new();
        for entry in self.cards.values_mut() {
            if now >= entry.expires_at {
                entry.single_use_token = None;
                if entry.card.state == ApprovalCardState::Pending {
                    entry.card.state = ApprovalCardState::Expired;
                    let _ = self.stager.update_card(&entry.card);
                    expired.push(entry.card.clone());
                }
            }
        }
        expired
    }

    /// Returns the stored [`ApprovalCard`] for `id`, if any.
    #[must_use]
    pub fn get(&self, id: ApprovalId) -> Option<&ApprovalCard> {
        self.cards.get(&id).map(|e| &e.card)
    }

    /// Returns the number of currently `Pending` cards (not yet expired or consumed).
    #[must_use]
    pub fn pending_count(&self, now: Instant) -> usize {
        self.cards
            .values()
            .filter(|e| e.card.state == ApprovalCardState::Pending && now < e.expires_at)
            .count()
    }

    /// Returns the total number of cards ever staged in this store.
    #[must_use]
    pub fn total_staged(&self) -> usize {
        self.cards.len()
    }
}

impl Default for AdmitApprovalStore {
    fn default() -> Self {
        Self::new()
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Atomically writes `bytes` to `path` with strict `0600` permissions and `O_NOFOLLOW`
/// symlink protection.
fn write_bytes_atomic_0600(path: &Path, bytes: &[u8]) -> Result<(), ApprovalError> {
    let parent = path.parent().ok_or_else(|| {
        ApprovalError::Path(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "approval file path has no parent directory",
        })
    })?;
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        ApprovalError::Path(PathError::InvalidPath {
            path: path.display().to_string(),
            reason: "approval file path has no valid UTF-8 filename",
        })
    })?;

    // `open_dir_nofollow` validates all ancestors have no symlinks and opens `parent` safely.
    let dir_fd = open_dir_nofollow(parent)?;
    let c_dest = path_to_cstring(Path::new(file_name))?;
    reject_symlink_at(&dir_fd, &c_dest, path)?;

    let seq = APPROVAL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(&tmp_name);
    let c_tmp_name = CString::new(tmp_name).map_err(|_| {
        ApprovalError::Path(PathError::InvalidPath {
            path: tmp_path.display().to_string(),
            reason: "temp filename contains interior NUL",
        })
    })?;

    // SAFETY: `dir_fd` is an open directory fd and `c_tmp_name` is a valid NUL-terminated C string.
    let raw_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            c_tmp_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw_fd < 0 {
        return Err(ApprovalError::Io {
            path: tmp_path,
            source: io::Error::last_os_error(),
        });
    }

    // SAFETY: `raw_fd` was just created exclusively by `openat` above.
    let mut tmp_file = unsafe { File::from_raw_fd(raw_fd) };
    let mut cleanup = TempCleanupGuard {
        dir_fd: &dir_fd,
        tmp_name: &c_tmp_name,
        armed: true,
    };

    // Enforce exact 0600 regardless of process umask.
    // SAFETY: `tmp_file` holds a valid open file descriptor.
    if unsafe { libc::fchmod(tmp_file.as_raw_fd(), 0o600) } != 0 {
        return Err(ApprovalError::Io {
            path: tmp_path,
            source: io::Error::last_os_error(),
        });
    }

    tmp_file
        .write_all(bytes)
        .and_then(|()| tmp_file.sync_all())
        .map_err(|source| ApprovalError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    drop(tmp_file);

    reject_symlink_at(&dir_fd, &c_dest, path)?;
    // SAFETY: `dir_fd` is valid and both names are valid NUL-terminated relative C strings.
    if unsafe {
        libc::renameat(
            dir_fd.as_raw_fd(),
            c_tmp_name.as_ptr(),
            dir_fd.as_raw_fd(),
            c_dest.as_ptr(),
        )
    } != 0
    {
        return Err(ApprovalError::Io {
            path: path.to_path_buf(),
            source: io::Error::last_os_error(),
        });
    }
    cleanup.armed = false;

    // SAFETY: `dir_fd` is a valid open directory fd; best-effort fsync for rename durability.
    let _ = unsafe { libc::fsync(dir_fd.as_raw_fd()) };
    Ok(())
}

fn reject_symlink_at(dir_fd: &OwnedFd, c_name: &CString, path: &Path) -> Result<(), ApprovalError> {
    let mut stat_buf: libc::stat = unsafe {
        // SAFETY: `libc::stat` is a plain C struct; zero-initialization is valid before `fstatat`.
        std::mem::zeroed()
    };
    // SAFETY: `dir_fd` is a valid directory fd and `c_name` is NUL-terminated.
    let rc = unsafe {
        libc::fstatat(
            dir_fd.as_raw_fd(),
            c_name.as_ptr(),
            &mut stat_buf,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 && (stat_buf.st_mode & libc::S_IFMT) == libc::S_IFLNK {
        return Err(ApprovalError::Path(PathError::SymlinkRejected {
            path: path.to_path_buf(),
        }));
    }
    Ok(())
}

struct TempCleanupGuard<'a> {
    dir_fd: &'a OwnedFd,
    tmp_name: &'a CString,
    armed: bool,
}

impl Drop for TempCleanupGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `dir_fd` is valid and `tmp_name` is a valid NUL-terminated C string.
            let _ = unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), self.tmp_name.as_ptr(), 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn approval_id_format_and_strict_parsing() -> Result<(), ApprovalError> {
        let id1 = ApprovalId::generate()?;
        let id2 = ApprovalId::generate()?;
        assert_ne!(id1, id2);

        let encoded = id1.encode();
        assert!(encoded.starts_with("apr_"));
        assert_eq!(encoded.len(), 36);
        assert_eq!(ApprovalId::parse(&encoded)?, id1);

        assert!(matches!(
            ApprovalId::parse(&encoded.to_uppercase()),
            Err(ApprovalError::InvalidApprovalId)
        ));
        assert!(matches!(
            ApprovalId::parse("peer_0123456789abcdef0123456789abcdef"),
            Err(ApprovalError::InvalidApprovalId)
        ));
        assert!(matches!(
            ApprovalId::parse("apr_short"),
            Err(ApprovalError::InvalidApprovalId)
        ));
        Ok(())
    }

    #[test]
    fn blake3_binding_single_use_and_ttl_expiry() -> Result<(), Box<dyn std::error::Error>> {
        let mut store = AdmitApprovalStore::new();
        assert_eq!(store.ttl(), Duration::from_secs(120));

        let now = Instant::now();
        let room_id = RoomId::generate()?;
        let peer_id = PeerId::generate()?;
        let display_name = DisplayName::parse("Alice")?;
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12));
        let card = store.stage_admit_peer(
            room_id,
            peer_id,
            &display_name,
            ip,
            Some("Mozilla/5.0\r\n\u{202E}Safari"),
            now,
        )?;

        assert_eq!(card.state, ApprovalCardState::Pending);
        assert_eq!(card.metadata.client_ip, Some(ip));
        assert_eq!(card.metadata.user_agent, "Mozilla/5.0Safari");
        assert_eq!(card.metadata.peer_id, Some(peer_id));
        assert_eq!(card.metadata.display_name.as_deref(), Some("Alice"));

        // Tampered payload must fail with PayloadMismatch
        let tampered = AdmitPeerPayload::new(room_id, peer_id, &DisplayName::parse("Mallory")?, ip)
            .to_canonical_bytes()?;
        assert!(matches!(
            store.approve(
                card.approval_id,
                ACTION_ADMIT_PEER,
                &tampered,
                now + Duration::from_secs(5)
            ),
            Err(ApprovalError::PayloadMismatch)
        ));

        // Exact payload succeeds
        let exact =
            AdmitPeerPayload::new(room_id, peer_id, &display_name, ip).to_canonical_bytes()?;
        let approved = store.approve(
            card.approval_id,
            ACTION_ADMIT_PEER,
            &exact,
            now + Duration::from_secs(10),
        )?;
        assert_eq!(approved.state, ApprovalCardState::Approved);

        // Replay fails closed
        assert!(matches!(
            store.approve(
                card.approval_id,
                ACTION_ADMIT_PEER,
                &exact,
                now + Duration::from_secs(11)
            ),
            Err(ApprovalError::AlreadyConsumed {
                state: ApprovalCardState::Approved
            })
        ));
        assert!(matches!(
            store.deny(card.approval_id, now + Duration::from_secs(11)),
            Err(ApprovalError::AlreadyConsumed {
                state: ApprovalCardState::Approved
            })
        ));

        // 120s TTL expiry check
        let card2 =
            store.stage_admit_peer(room_id, PeerId::generate()?, &display_name, ip, None, now)?;
        let exact2 = AdmitPeerPayload::new(
            room_id,
            card2.metadata.peer_id.ok_or("missing peer_id")?,
            &display_name,
            ip,
        )
        .to_canonical_bytes()?;
        assert!(matches!(
            store.approve(
                card2.approval_id,
                ACTION_ADMIT_PEER,
                &exact2,
                now + Duration::from_secs(120)
            ),
            Err(ApprovalError::Expired)
        ));
        assert_eq!(
            store.get(card2.approval_id).map(|c| c.state),
            Some(ApprovalCardState::Expired)
        );
        Ok(())
    }

    #[test]
    fn standalone_json_fallback_writes_mode_0600_and_persists_metadata()
    -> Result<(), Box<dyn std::error::Error>> {
        struct UnavailableCtl(AtomicUsize);
        impl ApprovalStager for UnavailableCtl {
            fn stage_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(ApprovalError::CtlUnavailable("owod not running".into()))
            }
            fn update_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
                Err(ApprovalError::CtlUnavailable("owod not running".into()))
            }
        }

        let base = std::env::temp_dir().join(format!(
            "owo-room-approval-test-{}-{}",
            std::process::id(),
            APPROVAL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let stager =
            OwoCtlOrFileStager::new(Some(Box::new(UnavailableCtl(AtomicUsize::new(0)))), &base);
        let fallback_path_dir = stager.fallback().dir().to_path_buf();
        let mut store = AdmitApprovalStore::with_stager(DEFAULT_APPROVAL_TTL, Box::new(stager));

        let now = Instant::now();
        let room_id = RoomId::generate()?;
        let peer_id = PeerId::generate()?;
        let name = DisplayName::parse("Bob")?;
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

        let card =
            store.stage_admit_peer(room_id, peer_id, &name, ip, Some("TestBrowser/1.0"), now)?;
        let file_path = fallback_path_dir.join(format!("{}.json", card.approval_id));
        let meta = std::fs::metadata(&file_path)?;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let raw = std::fs::read_to_string(&file_path)?;
        let persisted: ApprovalCard = serde_json::from_str(&raw)?;
        assert_eq!(persisted.approval_id, card.approval_id);
        assert_eq!(persisted.metadata.client_ip, Some(ip));
        assert_eq!(persisted.metadata.user_agent, "TestBrowser/1.0");
        assert_eq!(persisted.state, ApprovalCardState::Pending);

        // Deny updates the persisted 0600 file atomically
        store.deny(card.approval_id, now + Duration::from_secs(1))?;
        let meta_after = std::fs::metadata(&file_path)?;
        assert_eq!(meta_after.permissions().mode() & 0o777, 0o600);
        let persisted_after: ApprovalCard =
            serde_json::from_str(&std::fs::read_to_string(&file_path)?)?;
        assert_eq!(persisted_after.state, ApprovalCardState::Denied);

        let _ = std::fs::remove_dir_all(&base);
        Ok(())
    }

    #[test]
    fn failing_stager_update_preserves_pending_state() -> Result<(), Box<dyn std::error::Error>> {
        struct FailUpdateStager;
        impl ApprovalStager for FailUpdateStager {
            fn stage_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
                Ok(())
            }
            fn update_card(&self, _card: &ApprovalCard) -> Result<(), ApprovalError> {
                Err(ApprovalError::Io {
                    path: PathBuf::from("/nonexistent"),
                    source: io::Error::other("simulated disk failure"),
                })
            }
        }

        let mut store =
            AdmitApprovalStore::with_stager(DEFAULT_APPROVAL_TTL, Box::new(FailUpdateStager));
        let now = Instant::now();
        let room_id = RoomId::generate()?;
        let peer_id = PeerId::generate()?;
        let name = DisplayName::parse("Carol")?;
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9));

        let card = store.stage_admit_peer(room_id, peer_id, &name, ip, None, now)?;
        let exact = AdmitPeerPayload::new(room_id, peer_id, &name, ip).to_canonical_bytes()?;
        assert!(
            store
                .approve(card.approval_id, ACTION_ADMIT_PEER, &exact, now)
                .is_err()
        );
        assert_eq!(
            store.get(card.approval_id).map(|c| c.state),
            Some(ApprovalCardState::Pending)
        );
        assert!(store.deny(card.approval_id, now).is_err());
        assert_eq!(
            store.get(card.approval_id).map(|c| c.state),
            Some(ApprovalCardState::Pending)
        );
        Ok(())
    }

    #[test]
    fn single_use_token_never_persisted_and_enforces_anti_self_approval_and_blake3()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = std::env::temp_dir().join(format!(
            "owo-room-approval-token-test-{}-{}",
            std::process::id(),
            APPROVAL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut store = AdmitApprovalStore::with_fallback_dir(&base);
        let now = Instant::now();

        let params_a = serde_json::json!({ "url": "https://room.example.com", "max_peers": 4 });
        let params_b = serde_json::json!({ "max_peers": 4, "url": "https://room.example.com" });
        let canonical_a = canonicalize_json(&params_a)?;
        let canonical_b = canonicalize_json(&params_b)?;
        assert_eq!(canonical_a, canonical_b);

        let metadata = ApprovalCardMetadata {
            client_ip: None,
            user_agent: "mcp-agent".to_owned(),
            peer_id: None,
            display_name: None,
        };
        let card = store.stage_request(
            "owo_room_start_room",
            &canonical_a,
            "agent:mcp-client-1",
            metadata,
            now,
        )?;
        assert_eq!(store.list().len(), 1);

        // Anti-self-approval: same requester (including whitespace-padded) or non-human actor cannot confirm.
        assert!(matches!(
            store.confirm_approval(card.approval_id, "agent:mcp-client-1", true, now),
            Err(ApprovalError::SelfApprovalRejected)
        ));
        assert!(matches!(
            store.confirm_approval(card.approval_id, "  agent:mcp-client-1  ", true, now),
            Err(ApprovalError::SelfApprovalRejected)
        ));
        assert!(matches!(
            store.confirm_approval(card.approval_id, "agent:other", false, now),
            Err(ApprovalError::SelfApprovalRejected)
        ));

        // Distinct human confirms -> mints 256-bit in-memory token.
        let (confirmed, token) = store.confirm_approval(
            card.approval_id,
            "human:local-ui",
            true,
            now + Duration::from_secs(2),
        )?;
        assert_eq!(confirmed.state, ApprovalCardState::Approved);
        assert_eq!(format!("{token:?}"), "ApprovalToken([REDACTED])");
        let encoded_token = token.encode();
        assert_eq!(encoded_token.len(), 64);
        let parsed_token = ApprovalToken::parse(&encoded_token)?;
        assert!(parsed_token.ct_eq_token(&token));

        // Verify 0600 file on disk NEVER contains the raw 256-bit token.
        let file_path = base.join(format!("{}.json", card.approval_id));
        let meta = std::fs::metadata(&file_path)?;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let raw_json = std::fs::read_to_string(&file_path)?;
        assert!(!raw_json.contains(encoded_token.as_str()));
        assert!(!raw_json.contains("single_use_token"));

        // Mutated parameter fails closed with PayloadMismatch (and does not consume token).
        let mutated = canonicalize_json(
            &serde_json::json!({ "url": "https://evil.example.com", "max_peers": 4 }),
        )?;
        assert!(matches!(
            store.consume_token(
                card.approval_id,
                &token,
                "owo_room_start_room",
                &mutated,
                now + Duration::from_secs(3),
            ),
            Err(ApprovalError::PayloadMismatch)
        ));

        // Wrong token fails closed with TokenMismatch.
        let wrong_token = ApprovalToken::generate()?;
        assert!(matches!(
            store.consume_token(
                card.approval_id,
                &wrong_token,
                "owo_room_start_room",
                &canonical_b,
                now + Duration::from_secs(3),
            ),
            Err(ApprovalError::TokenMismatch)
        ));

        // Exact token + canonical payload succeeds once.
        let consumed = store.consume_token(
            card.approval_id,
            &token,
            "owo_room_start_room",
            &canonical_b,
            now + Duration::from_secs(4),
        )?;
        assert_eq!(consumed.approval_id, card.approval_id);

        // Replay of the same token fails closed.
        assert!(matches!(
            store.consume_token(
                card.approval_id,
                &token,
                "owo_room_start_room",
                &canonical_b,
                now + Duration::from_secs(5),
            ),
            Err(ApprovalError::TokenAlreadyUsed)
        ));

        let _ = std::fs::remove_dir_all(&base);
        Ok(())
    }
}
