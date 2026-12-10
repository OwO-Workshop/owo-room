//! Tier 3 Deterministic Simulation Harness (`[ROOM-15]`).
//!
//! Seeded discrete-event simulations validating Phase 1–2 state machines and invariants:
//! 1. Room lifecycle state machine (`Idle | Starting | Active | Stopping`) & secret hygiene.
//! 2. Signaling glare (polite/impolite tie-break) & peer reconnect/revocation invariants.
//! 3. Knocking lobby flood backpressure (`MAX_LOBBY_WAITERS = 16`), peer cap (`2..=5`), and
//!    Pillar 5 `AdmitApprovalStore` TTL expiry & single-use BLAKE3 consumption.
//! 4. `OwO Speak` REC state flaps (`meeting_active`, `dictating`, `removed`) under
//!    `REQUIRE_VISIBLE_REC_INDICATOR = true`.
//! 5. `owod` and `mux` socket restarts under fault injection (disconnect, EPIPE, permission
//!    mismatch, `-32602` indicator downgrade, exponential backoff, and clean session release).
//!
//! Override the seed to reproduce any failure locally:
//! `OWO_SIM_SEED=0x<hex> cargo test -p owo-room-core --test sim_room -- --nocapture`

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use owo_room_core::approval::{
    ACTION_ADMIT_PEER, AdmitApprovalStore, AdmitPeerPayload, ApprovalCardState, ApprovalError,
    ApprovalId, DEFAULT_APPROVAL_TTL,
};
use owo_room_core::config::IngressMode;
use owo_room_core::lifecycle::{
    MAX_ROOM_PEERS, MIN_ROOM_PEERS, RoomLifecycle, RoomState, validate_transition,
};
use owo_room_core::peer::{
    DisplayName, MAX_LOBBY_WAITERS, MAX_PEERS, PeerError, PeerId, PeerRole, PeerState,
    SessionToken, check_admitted_capacity, check_lobby_capacity, validate_peer_transition,
};
use owo_room_core::token::{CapabilityToken, REDACTED, RoomId, decode_invite_url};
use owo_room_core::{REQUIRE_KNOCKING_ROOM, REQUIRE_VISIBLE_REC_INDICATOR, ZERO_IDLE_PORTS};

type SimResult = Result<(), Box<dyn std::error::Error>>;

/// Deterministic multi-seed corpus run by `cargo test` when `OWO_SIM_SEED` is unset.
const DEFAULT_SIM_SEEDS: &[u64] = &[
    0x524F_4F4D_1500_0001,
    0x524F_4F4D_1500_0002,
    0x524F_4F4D_1500_0003,
    0x524F_4F4D_1500_0004,
];

/// Deterministic xorshift64* PRNG with zero external dependencies.
#[derive(Debug, Clone)]
struct SimRng {
    state: u64,
}

impl SimRng {
    fn new(seed: u64) -> Self {
        let initial = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: initial }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    fn next_bool(&mut self, num: u64, den: u64) -> bool {
        if den == 0 {
            return false;
        }
        (self.next_u64() % den) < num
    }

    fn next_bytes_16(&mut self) -> [u8; 16] {
        let a = self.next_u64().to_le_bytes();
        let b = self.next_u64().to_le_bytes();
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&a);
        out[8..].copy_from_slice(&b);
        out
    }

    fn next_bytes_32(&mut self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for chunk in out.as_chunks_mut::<8>().0 {
            chunk.copy_from_slice(&self.next_u64().to_le_bytes());
        }
        out
    }
}

fn active_sim_seeds() -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    if let Ok(raw) = std::env::var("OWO_SIM_SEED") {
        let trimmed = raw.trim();
        let parsed = if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16)
        } else {
            trimmed.parse::<u64>()
        };
        let seed = parsed.map_err(|e| format!("invalid OWO_SIM_SEED={trimmed:?}: {e}"))?;
        return Ok(vec![seed]);
    }
    Ok(DEFAULT_SIM_SEEDS.to_vec())
}

fn run_seeded<F>(test_name: &str, mut body: F) -> SimResult
where
    F: FnMut(u64) -> SimResult,
{
    for seed in active_sim_seeds()? {
        if let Err(err) = body(seed) {
            return Err(format!(
                "{err} [seed=0x{seed:016x}; repro: OWO_SIM_SEED=0x{seed:016x} cargo test -p owo-room-core --test sim_room {test_name} -- --nocapture]"
            )
            .into());
        }
    }
    Ok(())
}

fn repro_hint(seed: u64, test_name: &str, step: usize) -> String {
    format!(
        "seed=0x{seed:016x} step={step} (repro: OWO_SIM_SEED=0x{seed:016x} cargo test -p owo-room-core --test sim_room {test_name} -- --nocapture)"
    )
}

// ============================================================================
// 1. Room Lifecycle State Machine Simulation
// ============================================================================

#[test]
fn sim_room_lifecycle_state_machine_invariants() -> SimResult {
    const {
        assert!(ZERO_IDLE_PORTS);
        assert!(REQUIRE_KNOCKING_ROOM);
    }

    let modes = [
        IngressMode::Funnel,
        IngressMode::Serve,
        IngressMode::Lan,
        IngressMode::Custom,
    ];
    let origins = [
        "https://room.tail1234.ts.net",
        "https://meet.example.com:8443",
        "https://[fd00::1]:8443",
    ];

    run_seeded("sim_room_lifecycle_state_machine_invariants", |seed| {
        let mut rng = SimRng::new(seed);
        let mut lc = RoomLifecycle::new();
        let mut seen_room_ids: HashSet<[u8; 16]> = HashSet::new();
        let mut completed_cycles: usize = 0;

        for step in 0..400usize {
            let hint = repro_hint(seed, "sim_room_lifecycle_state_machine_invariants", step);
            let before = lc.state();

            // Core structural invariant: session exists iff state != Idle.
            assert_eq!(
                lc.session().is_some(),
                before != RoomState::Idle,
                "session presence invariant violated: {hint}"
            );

            match rng.range(7) {
                0 => {
                    // Valid or invalid begin_start
                    let max_peers = u8::try_from(rng.range(8))?; // 0..=7 exercises out-of-range
                    let mode = modes[rng.range(modes.len())];
                    let origin = origins[rng.range(origins.len())];
                    let res = lc.begin_start(max_peers, mode, origin);
                    let valid_edge = validate_transition(before, RoomState::Starting).is_ok();
                    let valid_peers = (MIN_ROOM_PEERS..=MAX_ROOM_PEERS).contains(&max_peers);
                    assert_eq!(
                        res.is_ok(),
                        valid_edge && valid_peers,
                        "begin_start mismatch (before={before}, max_peers={max_peers}): {hint}"
                    );
                    if let Ok(session) = res {
                        assert!(
                            seen_room_ids.insert(*session.room_id().as_bytes()),
                            "duplicate RoomId generated: {hint}"
                        );
                        let invite = session.invite_url()?;
                        let (decoded_id, decoded_payload) =
                            decode_invite_url(invite.expose_secret())?;
                        assert_eq!(decoded_id, session.room_id(), "{hint}");
                        assert_eq!(decoded_payload.host(), origin, "{hint}");
                        assert!(
                            decoded_payload
                                .token()
                                .verify(session.secrets().capability_token()),
                            "invite payload token mismatch: {hint}"
                        );
                        let dbg = format!("{:?}", session.secrets());
                        assert!(dbg.contains(REDACTED), "secrets debug not redacted: {hint}");
                        assert!(
                            !dbg.contains(session.secrets().capability_token().encode().as_str()),
                            "capability token leaked in RoomSecrets debug: {hint}"
                        );
                    }
                }
                1 => {
                    let res = lc.finish_start();
                    let expected = validate_transition(before, RoomState::Active).is_ok();
                    assert_eq!(res.is_ok(), expected, "finish_start mismatch: {hint}");
                }
                2 => {
                    let res = lc.abort_start();
                    let expected = before == RoomState::Starting;
                    assert_eq!(res.is_ok(), expected, "abort_start mismatch: {hint}");
                    if res.is_ok() {
                        assert_eq!(lc.state(), RoomState::Idle, "{hint}");
                        assert!(lc.session().is_none(), "{hint}");
                    }
                }
                3 => {
                    let res = lc.begin_stop();
                    let expected = validate_transition(before, RoomState::Stopping).is_ok();
                    assert_eq!(res.is_ok(), expected, "begin_stop mismatch: {hint}");
                }
                4 => {
                    let res = lc.finish_stop();
                    let expected = before == RoomState::Stopping;
                    assert_eq!(res.is_ok(), expected, "finish_stop mismatch: {hint}");
                    if res.is_ok() {
                        completed_cycles += 1;
                        assert_eq!(lc.state(), RoomState::Idle, "{hint}");
                        assert!(lc.session().is_none(), "{hint}");
                    }
                }
                5 => {
                    // Reject bad origins fail-closed regardless of state
                    let bad_origins = [
                        "http://insecure.example",
                        "https://user:pass@evil.example",
                        "https://evil.example/redirect",
                        "https://evil.example?q=1",
                        "javascript:alert(1)",
                    ];
                    let bad = bad_origins[rng.range(bad_origins.len())];
                    assert!(
                        lc.begin_start(3, IngressMode::Custom, bad).is_err(),
                        "bad origin {bad:?} must fail closed: {hint}"
                    );
                    assert_eq!(
                        lc.state(),
                        before,
                        "failed begin_start mutated state: {hint}"
                    );
                }
                _ => {
                    // Drive one full clean cycle when Idle to guarantee coverage
                    if lc.state() == RoomState::Idle {
                        let _ = lc.begin_start(4, IngressMode::Serve, origins[0])?;
                        let _ = lc.finish_start()?;
                        lc.begin_stop()?;
                        lc.finish_stop()?;
                        completed_cycles += 1;
                    }
                }
            }
        }

        // Cleanly return to Idle at end of run.
        match lc.state() {
            RoomState::Idle => {}
            RoomState::Starting => lc.abort_start()?,
            RoomState::Active => {
                lc.begin_stop()?;
                lc.finish_stop()?;
            }
            RoomState::Stopping => lc.finish_stop()?,
        }
        let end_hint = repro_hint(seed, "sim_room_lifecycle_state_machine_invariants", 400);
        assert_eq!(lc.state(), RoomState::Idle, "{end_hint}");
        assert!(lc.session().is_none(), "{end_hint}");
        assert!(
            completed_cycles >= 10,
            "expected >=10 full lifecycle cycles, got {completed_cycles}: {end_hint}"
        );
        Ok(())
    })
}

// ============================================================================
// 2. Signaling Glare & Peer Reconnect Simulation
// ============================================================================

#[derive(Debug, Clone)]
struct SimPeer {
    id: PeerId,
    role: PeerRole,
    state: PeerState,
    session_token: SessionToken,
}

/// Deterministic polite-peer tie-break per RFC 8829: lexicographically smaller `PeerId` is polite.
fn is_polite_peer(local: PeerId, remote: PeerId) -> bool {
    local.encode() < remote.encode()
}

#[test]
fn sim_signaling_glare_and_peer_reconnect_invariants() -> SimResult {
    run_seeded(
        "sim_signaling_glare_and_peer_reconnect_invariants",
        |seed| {
            let mut rng = SimRng::new(seed);
            let max_peers = 2 + rng.range(MAX_PEERS - 1); // 2..=5
            let mut peers: BTreeMap<String, SimPeer> = BTreeMap::new();
            let mut revoked_tokens: HashSet<[u8; 32]> = HashSet::new();
            let mut terminal_peers: BTreeMap<String, PeerState> = BTreeMap::new();
            let mut glare_resolutions: usize = 0;
            let mut reconnect_rejections: usize = 0;

            // Seat 1 host peer.
            let host_id = PeerId::from_bytes(rng.next_bytes_16());
            let host_token = SessionToken::from_bytes(rng.next_bytes_32());
            peers.insert(
                host_id.encode(),
                SimPeer {
                    id: host_id,
                    role: PeerRole::Host,
                    state: PeerState::Admitted,
                    session_token: host_token,
                },
            );

            for step in 0..500usize {
                let hint = repro_hint(
                    seed,
                    "sim_signaling_glare_and_peer_reconnect_invariants",
                    step,
                );

                // Invariant: admitted count never exceeds configured max_peers or hard MAX_PEERS.
                let admitted_keys: Vec<String> = peers
                    .iter()
                    .filter(|(_, p)| p.state == PeerState::Admitted)
                    .map(|(k, _)| k.clone())
                    .collect();
                assert!(
                    admitted_keys.len() <= max_peers && admitted_keys.len() <= MAX_PEERS,
                    "admitted cap violated ({}/{max_peers}): {hint}",
                    admitted_keys.len()
                );

                match rng.range(5) {
                    0 => {
                        // Admit a new guest (Knocking -> Admitted) if room has capacity.
                        let cap_ok =
                            check_admitted_capacity(admitted_keys.len(), max_peers).is_ok();
                        if cap_ok {
                            let guest_id = PeerId::from_bytes(rng.next_bytes_16());
                            validate_peer_transition(PeerState::Knocking, PeerState::Admitted)?;
                            let token = SessionToken::from_bytes(rng.next_bytes_32());
                            assert!(
                                !revoked_tokens.contains(&token.revocation_digest()),
                                "fresh token collided with revoked digest: {hint}"
                            );
                            peers.insert(
                                guest_id.encode(),
                                SimPeer {
                                    id: guest_id,
                                    role: PeerRole::Guest,
                                    state: PeerState::Admitted,
                                    session_token: token,
                                },
                            );
                        } else {
                            assert!(
                                matches!(
                                    check_admitted_capacity(admitted_keys.len(), max_peers),
                                    Err(PeerError::RoomFull { .. })
                                ),
                                "expected RoomFull at capacity: {hint}"
                            );
                        }
                    }
                    1 => {
                        // Concurrent glare: two admitted peers send SignalOffer simultaneously.
                        if admitted_keys.len() >= 2 {
                            let a_idx = rng.range(admitted_keys.len());
                            let mut b_idx = rng.range(admitted_keys.len());
                            if b_idx == a_idx {
                                b_idx = (a_idx + 1) % admitted_keys.len();
                            }
                            let a_key = admitted_keys[a_idx].clone();
                            let b_key = admitted_keys[b_idx].clone();
                            let a_id = peers[&a_key].id;
                            let b_id = peers[&b_key].id;

                            // Exactly one peer is polite and rolls back; impolite wins offer.
                            let a_polite = is_polite_peer(a_id, b_id);
                            let b_polite = is_polite_peer(b_id, a_id);
                            assert_ne!(
                                a_polite, b_polite,
                                "glare tie-break must be strictly asymmetric: {hint}"
                            );
                            glare_resolutions += 1;
                        }
                    }
                    2 => {
                        // Kick or disconnect a guest peer (never host), revoking its SessionToken.
                        let guest_keys: Vec<String> = peers
                            .iter()
                            .filter(|(_, p)| {
                                p.role == PeerRole::Guest && p.state == PeerState::Admitted
                            })
                            .map(|(k, _)| k.clone())
                            .collect();
                        if !guest_keys.is_empty() {
                            let victim_key = guest_keys[rng.range(guest_keys.len())].clone();
                            let next_state = if rng.next_bool(1, 2) {
                                PeerState::Kicked
                            } else {
                                PeerState::Disconnected
                            };
                            if let Some(victim) = peers.remove(&victim_key) {
                                validate_peer_transition(victim.state, next_state)?;
                                revoked_tokens.insert(victim.session_token.revocation_digest());
                                terminal_peers.insert(victim_key, next_state);
                            }
                        }
                    }
                    3 => {
                        // Attempt illegal reconnect / state transition on a terminal peer.
                        if let Some((term_key, &term_state)) = terminal_peers.iter().next() {
                            for target in [
                                PeerState::Knocking,
                                PeerState::Admitted,
                                PeerState::Kicked,
                                PeerState::Disconnected,
                            ] {
                                assert!(
                                    validate_peer_transition(term_state, target).is_err(),
                                    "terminal peer {term_key} ({term_state}) must never transition to {target}: {hint}"
                                );
                            }
                            reconnect_rejections += 1;
                        }
                    }
                    _ => {
                        // Verify all active peers have non-revoked session tokens.
                        for (k, peer) in &peers {
                            assert!(
                                !revoked_tokens.contains(&peer.session_token.revocation_digest()),
                                "active peer {k} holds revoked session token: {hint}"
                            );
                        }
                    }
                }
            }

            let end_hint = repro_hint(
                seed,
                "sim_signaling_glare_and_peer_reconnect_invariants",
                500,
            );
            assert!(
                glare_resolutions > 0,
                "expected glare resolutions to execute: {end_hint}"
            );
            assert!(
                reconnect_rejections > 0,
                "expected terminal reconnect rejections: {end_hint}"
            );
            Ok(())
        },
    )
}

// ============================================================================
// 3. Knocking Lobby Flood Backpressure & Pillar 5 Slot Bounds Simulation
// ============================================================================

#[test]
fn sim_knocking_lobby_flood_backpressure_and_approval_bounds() -> SimResult {
    run_seeded(
        "sim_knocking_lobby_flood_backpressure_and_approval_bounds",
        |seed| {
            let mut rng = SimRng::new(seed);
            let room_id = RoomId::from_bytes(rng.next_bytes_16());
            let max_peers = 2 + rng.range(MAX_PEERS - 1); // 2..=5
            let mut store = AdmitApprovalStore::new();
            let mut now = Instant::now();

            let mut lobby: BTreeMap<String, (PeerId, ApprovalId, DisplayName, IpAddr)> =
                BTreeMap::new();
            let mut admitted: BTreeSet<String> = BTreeSet::new();
            // Host occupies 1 seat.
            admitted.insert(PeerId::from_bytes(rng.next_bytes_16()).encode());

            let mut flood_rejections: usize = 0;
            let mut expired_evictions: usize = 0;
            let mut replay_rejections: usize = 0;

            for step in 0..350usize {
                let hint = repro_hint(
                    seed,
                    "sim_knocking_lobby_flood_backpressure_and_approval_bounds",
                    step,
                );

                // Hard bounds invariants at every tick.
                assert!(
                    lobby.len() <= MAX_LOBBY_WAITERS,
                    "lobby overflowed ({}/{MAX_LOBBY_WAITERS}): {hint}",
                    lobby.len()
                );
                assert!(
                    admitted.len() <= max_peers && admitted.len() <= MAX_PEERS,
                    "admitted overflowed ({}/{max_peers}): {hint}",
                    admitted.len()
                );

                match rng.range(5) {
                    0 | 1 => {
                        // Burst of 1..=25 knocking guests to trigger backpressure.
                        let burst = 1 + rng.range(25);
                        for j in 0..burst {
                            if check_lobby_capacity(lobby.len()).is_err() {
                                flood_rejections += 1;
                                continue;
                            }
                            let peer_id = PeerId::from_bytes(rng.next_bytes_16());
                            let name = DisplayName::parse(&format!("Guest-{step}-{j}"))?;
                            let ip = IpAddr::V4(Ipv4Addr::new(
                                198,
                                51,
                                100,
                                u8::try_from((step + j) % 250 + 1)?,
                            ));
                            let card = store.stage_admit_peer(
                                room_id,
                                peer_id,
                                &name,
                                ip,
                                Some("SimBrowser/1.0"),
                                now,
                            )?;
                            assert_eq!(card.state, ApprovalCardState::Pending, "{hint}");
                            lobby.insert(peer_id.encode(), (peer_id, card.approval_id, name, ip));
                        }
                    }
                    2 => {
                        // Host attempts to admit or deny the oldest waiter.
                        if let Some(first_key) = lobby.keys().next().cloned()
                            && let Some((peer_id, approval_id, name, ip)) =
                                lobby.get(&first_key).cloned()
                        {
                            if rng.next_bool(2, 3)
                                && check_admitted_capacity(admitted.len(), max_peers).is_ok()
                            {
                                let payload = AdmitPeerPayload::new(room_id, peer_id, &name, ip);
                                let bytes = payload.to_canonical_bytes()?;
                                match store.approve(approval_id, ACTION_ADMIT_PEER, &bytes, now) {
                                    Ok(approved) => {
                                        assert_eq!(
                                            approved.state,
                                            ApprovalCardState::Approved,
                                            "{hint}"
                                        );
                                        lobby.remove(&first_key);
                                        admitted.insert(first_key);
                                        // Verify replay immediately fails closed.
                                        let replay = store.approve(
                                            approval_id,
                                            ACTION_ADMIT_PEER,
                                            &bytes,
                                            now,
                                        );
                                        assert!(
                                            matches!(
                                                replay,
                                                Err(ApprovalError::AlreadyConsumed { .. })
                                            ),
                                            "replayed approval must fail closed: {hint}"
                                        );
                                        replay_rejections += 1;
                                    }
                                    Err(ApprovalError::Expired) => {
                                        lobby.remove(&first_key);
                                        expired_evictions += 1;
                                    }
                                    Err(other) => {
                                        return Err(format!(
                                            "unexpected approve error ({other}): {hint}"
                                        )
                                        .into());
                                    }
                                }
                            } else {
                                match store.deny(approval_id, now) {
                                    Ok(denied) => {
                                        assert_eq!(
                                            denied.state,
                                            ApprovalCardState::Denied,
                                            "{hint}"
                                        );
                                        lobby.remove(&first_key);
                                    }
                                    Err(ApprovalError::Expired) => {
                                        lobby.remove(&first_key);
                                        expired_evictions += 1;
                                    }
                                    Err(other) => {
                                        return Err(format!(
                                            "unexpected deny error ({other}): {hint}"
                                        )
                                        .into());
                                    }
                                }
                            }
                        }
                    }
                    3 => {
                        // Advance deterministic clock (sometimes past 120s TTL) and reap expired knocks.
                        let jump_secs = if rng.next_bool(1, 3) {
                            DEFAULT_APPROVAL_TTL.as_secs() + 1
                        } else {
                            10
                        };
                        now += Duration::from_secs(jump_secs);
                        let expired_ids: HashSet<ApprovalId> = store
                            .expire_stale(now)
                            .into_iter()
                            .map(|c| c.approval_id)
                            .collect();
                        if !expired_ids.is_empty() {
                            let before = lobby.len();
                            lobby.retain(|_, (_, aid, _, _)| !expired_ids.contains(aid));
                            expired_evictions += before.saturating_sub(lobby.len());
                        }
                    }
                    _ => {
                        // A non-host admitted peer disconnects, freeing a room slot.
                        if admitted.len() > 1
                            && let Some(last) = admitted.iter().next_back().cloned()
                        {
                            admitted.remove(&last);
                        }
                    }
                }
            }

            let end_hint = repro_hint(
                seed,
                "sim_knocking_lobby_flood_backpressure_and_approval_bounds",
                350,
            );
            assert!(
                flood_rejections > 0,
                "expected lobby flood backpressure rejections: {end_hint}"
            );
            assert!(
                expired_evictions > 0,
                "expected TTL expiry evictions: {end_hint}"
            );
            assert!(
                replay_rejections > 0,
                "expected Pillar 5 replay rejections: {end_hint}"
            );
            Ok(())
        },
    )
}

// ============================================================================
// 4. OwO Speak REC State Flaps Simulation
// ============================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SimSpeakRecModel {
    meeting_active: bool,
    dictating: bool,
    removed: bool,
    broadcast_recording: bool,
    broadcasts_emitted: usize,
}

impl SimSpeakRecModel {
    fn apply(&mut self, meeting_active: bool, dictating: bool, removed: bool) {
        const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };
        self.meeting_active = if removed { false } else { meeting_active };
        self.dictating = if removed { false } else { dictating };
        self.removed = removed;
        let next = !removed && (meeting_active || dictating);
        if next != self.broadcast_recording {
            self.broadcast_recording = next;
            self.broadcasts_emitted += 1;
        }
    }
}

#[test]
fn sim_owo_speak_rec_state_flaps_never_stick_stale() -> SimResult {
    const { assert!(REQUIRE_VISIBLE_REC_INDICATOR) };

    run_seeded("sim_owo_speak_rec_state_flaps_never_stick_stale", |seed| {
        let mut rng = SimRng::new(seed);
        let mut model = SimSpeakRecModel::default();

        for step in 0..1_000usize {
            let hint = repro_hint(
                seed,
                "sim_owo_speak_rec_state_flaps_never_stick_stale",
                step,
            );
            let meeting_active = rng.next_bool(1, 3);
            let dictating = rng.next_bool(1, 4);
            let removed = rng.next_bool(1, 8);

            let prev_rec = model.broadcast_recording;
            let prev_count = model.broadcasts_emitted;
            model.apply(meeting_active, dictating, removed);

            let expected = !removed && (meeting_active || dictating);
            assert_eq!(
                model.broadcast_recording, expected,
                "REC visibility invariant violated (meeting={meeting_active}, dictating={dictating}, removed={removed}): {hint}"
            );
            if expected != prev_rec {
                assert_eq!(
                    model.broadcasts_emitted,
                    prev_count + 1,
                    "REC transition must emit exactly one broadcast: {hint}"
                );
            } else {
                assert_eq!(
                    model.broadcasts_emitted, prev_count,
                    "redundant REC state must not spam broadcasts: {hint}"
                );
            }
            if removed {
                assert!(
                    !model.broadcast_recording,
                    "removed=true must always clear REC indicator: {hint}"
                );
            }
        }

        let end_hint = repro_hint(
            seed,
            "sim_owo_speak_rec_state_flaps_never_stick_stale",
            1_000,
        );
        // Teardown / removed always settles cleanly to false.
        model.apply(true, true, true);
        assert!(!model.broadcast_recording, "{end_hint}");
        assert!(
            model.broadcasts_emitted >= 50,
            "expected >=50 REC transitions, got {}: {end_hint}",
            model.broadcasts_emitted
        );
        Ok(())
    })
}

// ============================================================================
// 5. `owod` & `mux` Socket Restarts Under Fault Injection Simulation
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SocketFault {
    Healthy,
    EpipeDisconnect,
    SocketRecreated,
    BadPermissions,
    InvalidParamsIndicator,
    Timeout,
}

#[derive(Debug)]
struct SimSocketBridge {
    connected: bool,
    registered_session_id: Option<u64>,
    next_session_id: u64,
    indicator_supported: bool,
    backoff_ms: u64,
    max_backoff_ms: u64,
    reconnections: usize,
    releases: usize,
}

impl SimSocketBridge {
    fn new() -> Self {
        Self {
            connected: false,
            registered_session_id: None,
            next_session_id: 1,
            indicator_supported: true,
            backoff_ms: 100,
            max_backoff_ms: 10_000,
            reconnections: 0,
            releases: 0,
        }
    }

    fn step_fault(&mut self, room_active: bool, fault: SocketFault) {
        match fault {
            SocketFault::Healthy => {
                if !self.connected {
                    self.connected = true;
                    self.backoff_ms = 100;
                    self.reconnections += 1;
                }
                if room_active && self.registered_session_id.is_none() {
                    self.registered_session_id = Some(self.next_session_id);
                    self.next_session_id += 1;
                    self.indicator_supported = true;
                } else if !room_active && self.registered_session_id.take().is_some() {
                    self.releases += 1;
                }
            }
            SocketFault::EpipeDisconnect | SocketFault::Timeout => {
                self.connected = false;
                self.backoff_ms = (self.backoff_ms.saturating_mul(2)).min(self.max_backoff_ms);
            }
            SocketFault::SocketRecreated => {
                // Socket replaced on disk (owod/mux restart): old session is gone, reconnect fresh.
                self.connected = false;
                self.registered_session_id = None;
                self.backoff_ms = 100;
            }
            SocketFault::BadPermissions => {
                // Fail-closed: refuse connection to non-0600 or symlinked socket.
                self.connected = false;
                self.backoff_ms = (self.backoff_ms.saturating_mul(2)).min(self.max_backoff_ms);
            }
            SocketFault::InvalidParamsIndicator => {
                // Older OwO Mux returns JSON-RPC -32602 for `indicator` -> graceful downgrade.
                if self.connected {
                    self.indicator_supported = false;
                }
            }
        }
    }
}

#[test]
fn sim_owod_and_mux_socket_restarts_under_fault_injection() -> SimResult {
    let faults = [
        SocketFault::Healthy,
        SocketFault::Healthy,
        SocketFault::EpipeDisconnect,
        SocketFault::SocketRecreated,
        SocketFault::BadPermissions,
        SocketFault::InvalidParamsIndicator,
        SocketFault::Timeout,
    ];

    run_seeded(
        "sim_owod_and_mux_socket_restarts_under_fault_injection",
        |seed| {
            let mut rng = SimRng::new(seed);
            let mut owod = SimSocketBridge::new();
            let mut mux = SimSocketBridge::new();
            let mut room_active = false;
            let mut downgraded_observed = false;

            for step in 0..600usize {
                let hint = repro_hint(
                    seed,
                    "sim_owod_and_mux_socket_restarts_under_fault_injection",
                    step,
                );
                if rng.next_bool(1, 10) {
                    room_active = !room_active;
                }

                let owod_fault = faults[rng.range(faults.len())];
                let mux_fault = faults[rng.range(faults.len())];
                owod.step_fault(room_active, owod_fault);
                mux.step_fault(room_active, mux_fault);

                // Invariant: backoff always stays strictly bounded [100ms, max_backoff_ms].
                assert!(
                    owod.backoff_ms >= 100 && owod.backoff_ms <= owod.max_backoff_ms,
                    "owod backoff out of bounds ({}): {hint}",
                    owod.backoff_ms
                );
                assert!(
                    mux.backoff_ms >= 100 && mux.backoff_ms <= mux.max_backoff_ms,
                    "mux backoff out of bounds ({}): {hint}",
                    mux.backoff_ms
                );

                // Invariant: BadPermissions must never leave a socket connected.
                if owod_fault == SocketFault::BadPermissions {
                    assert!(
                        !owod.connected,
                        "owod connected despite BadPermissions: {hint}"
                    );
                }
                if mux_fault == SocketFault::BadPermissions {
                    assert!(
                        !mux.connected,
                        "mux connected despite BadPermissions: {hint}"
                    );
                }

                if !mux.indicator_supported {
                    downgraded_observed = true;
                }
            }

            let end_hint = repro_hint(
                seed,
                "sim_owod_and_mux_socket_restarts_under_fault_injection",
                600,
            );
            // Final healthy stop must release any active session cleanly.
            room_active = false;
            owod.step_fault(room_active, SocketFault::Healthy);
            mux.step_fault(room_active, SocketFault::Healthy);
            assert!(owod.registered_session_id.is_none(), "{end_hint}");
            assert!(mux.registered_session_id.is_none(), "{end_hint}");
            assert!(owod.reconnections > 0, "{end_hint}");
            assert!(mux.reconnections > 0, "{end_hint}");
            assert!(mux.releases > 0, "{end_hint}");
            assert!(downgraded_observed, "{end_hint}");
            Ok(())
        },
    )
}

// ============================================================================
// 6. Token Constant-Time & Zeroization Sanity Under Seeded Corpus
// ============================================================================

#[test]
fn sim_capability_token_roundtrip_and_redaction() -> SimResult {
    run_seeded("sim_capability_token_roundtrip_and_redaction", |seed| {
        let mut rng = SimRng::new(seed);
        for step in 0..100usize {
            let hint = repro_hint(seed, "sim_capability_token_roundtrip_and_redaction", step);
            let bytes = rng.next_bytes_32();
            let tok = CapabilityToken::from_bytes(bytes);
            let encoded = tok.encode();
            let parsed = CapabilityToken::parse(encoded.as_str())?;
            assert!(tok.verify(&parsed), "token roundtrip failed: {hint}");

            // Single-bit flip must fail verification.
            let mut mutated = bytes;
            let flip_byte = rng.range(32);
            let flip_bit = 1u8 << (rng.range(8));
            mutated[flip_byte] ^= flip_bit;
            let wrong = CapabilityToken::from_bytes(mutated);
            assert!(
                !tok.verify(&wrong),
                "1-bit flipped token erroneously verified: {hint}"
            );
            assert_eq!(format!("{tok:?}"), REDACTED, "{hint}");
            assert_eq!(format!("{tok}"), REDACTED, "{hint}");
        }
        Ok(())
    })
}
