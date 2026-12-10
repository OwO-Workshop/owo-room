//! Atomic global Phase 3 terminal co-working Kill-Switch (`[ROOM-12]`).
//!
//! Enforces:
//! - Zero macOS global hotkey / `CGEventTap` / Carbon registration in headless `owo-roomd`
//!   (preserves zero-TCC headless daemon; workspace hotkey lives in `OwO Mux.app` calling
//!   `revoke_terminal_share` and in-window inside `owo ui room`).
//! - Atomic global cancellation (`AtomicBool` + `tokio::sync::watch` generation broadcast).
//! - Immediately revokes all active [`PtyGrant`](crate::pty_grants::PtyGrant)s, rejects new
//!   `/ws/pty/*` handshakes, and severs every active `/ws/pty/*` stream within `<= 50 ms`.
//! - Emits a structured `kill_switch_triggered` entry to `pty-audit.jsonl`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use owo_ctl::{LogContext, LogLevel};
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{Notify, watch};

use crate::logging::emit_room_log;
use crate::pty_audit::{PtyAuditEvent, PtyAuditLogger};
use crate::pty_grants::PtyGrantStore;

/// Hard SLA ceiling for severing all active `/ws/pty/*` streams on kill-switch trigger (`50 ms`).
pub const KILL_SWITCH_SLA: Duration = Duration::from_millis(50);

/// Errors returned when registering a new `/ws/pty/*` stream against [`KillSwitch`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum KillSwitchError {
    /// Kill-switch is currently triggered; all new `/ws/pty/*` handshakes are rejected.
    #[error("terminal co-working kill-switch is active")]
    Triggered,
}

/// Summary returned by [`KillSwitch::trigger`] and [`KillSwitch::trigger_and_wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KillSwitchReport {
    /// Whether this call performed the `false -> true` transition (idempotent repeats return `false`).
    pub newly_triggered: bool,
    /// Number of active [`PtyGrant`](crate::pty_grants::PtyGrant)s atomically revoked.
    pub revoked_grant_count: usize,
    /// Number of active `/ws/pty/*` streams active at trigger time (and signaled to close).
    pub severed_stream_count: usize,
    /// Elapsed teardown latency in milliseconds.
    pub elapsed_ms: u64,
}

/// RAII guard registered for each active `/ws/pty/*` WebSocket stream.
///
/// Dropping the guard decrements the active stream counter and notifies any waiter in
/// [`KillSwitch::trigger_and_wait`].
pub struct ActivePtyStreamGuard {
    cancel_rx: watch::Receiver<u64>,
    generation_at_attach: u64,
    active_streams: Arc<AtomicUsize>,
    stream_closed: Arc<Notify>,
}

impl ActivePtyStreamGuard {
    /// Waits asynchronously until the kill-switch fires (returns immediately if already fired).
    pub async fn cancelled(&mut self) {
        if *self.cancel_rx.borrow() != self.generation_at_attach {
            return;
        }
        let target = self.generation_at_attach;
        let _ = self.cancel_rx.wait_for(|&current| current != target).await;
    }

    /// Returns `true` if the kill-switch has already fired since this stream attached.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow() != self.generation_at_attach
    }
}

impl Drop for ActivePtyStreamGuard {
    fn drop(&mut self) {
        self.active_streams.fetch_sub(1, Ordering::SeqCst);
        self.stream_closed.notify_waiters();
    }
}

/// Atomic global Kill-Switch for all Phase 3 `/ws/pty/*` streams and grants.
pub struct KillSwitch {
    triggered: AtomicBool,
    generation: AtomicU64,
    cancel_tx: watch::Sender<u64>,
    active_streams: Arc<AtomicUsize>,
    stream_closed: Arc<Notify>,
}

impl KillSwitch {
    /// Creates a new armed (non-triggered) [`KillSwitch`].
    #[must_use]
    pub fn new() -> Self {
        let (cancel_tx, _) = watch::channel(0_u64);
        Self {
            triggered: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            cancel_tx,
            active_streams: Arc::new(AtomicUsize::new(0)),
            stream_closed: Arc::new(Notify::new()),
        }
    }

    /// Returns `true` when the kill-switch is currently engaged.
    #[must_use]
    pub fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::SeqCst)
    }

    /// Returns the number of currently active `/ws/pty/*` streams tracked by this kill-switch.
    #[must_use]
    pub fn active_stream_count(&self) -> usize {
        self.active_streams.load(Ordering::SeqCst)
    }

    /// Subscribes a new `/ws/pty/*` stream. Fails closed if the kill-switch is engaged.
    pub fn register_stream(&self) -> Result<ActivePtyStreamGuard, KillSwitchError> {
        if self.is_triggered() {
            return Err(KillSwitchError::Triggered);
        }
        let current_gen = self.generation.load(Ordering::SeqCst);
        let cancel_rx = self.cancel_tx.subscribe();
        self.active_streams.fetch_add(1, Ordering::SeqCst);

        // Re-check after incrementing with SeqCst to close any aarch64 store-load window
        // with concurrent `trigger()`.
        if self.is_triggered() || self.generation.load(Ordering::SeqCst) != current_gen {
            self.active_streams.fetch_sub(1, Ordering::SeqCst);
            self.stream_closed.notify_waiters();
            return Err(KillSwitchError::Triggered);
        }

        Ok(ActivePtyStreamGuard {
            cancel_rx,
            generation_at_attach: current_gen,
            active_streams: Arc::clone(&self.active_streams),
            stream_closed: Arc::clone(&self.stream_closed),
        })
    }

    fn latch_and_revoke(&self, grants: &PtyGrantStore) -> (bool, usize, usize) {
        let newly_triggered = !self.triggered.swap(true, Ordering::SeqCst);
        let severed_stream_count = self.active_streams.load(Ordering::SeqCst);
        let next_gen = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        self.cancel_tx.send_replace(next_gen);

        let revoked_grant_count = grants.revoke_all("kill_switch").len();
        (newly_triggered, revoked_grant_count, severed_stream_count)
    }

    fn finish_report(
        started: Instant,
        newly_triggered: bool,
        revoked_grant_count: usize,
        severed_stream_count: usize,
        audit: Option<&PtyAuditLogger>,
    ) -> KillSwitchReport {
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Some(logger) = audit {
            logger.record_or_log(&PtyAuditEvent::KillSwitchTriggered {
                revoked_grant_count,
                severed_stream_count,
                elapsed_ms,
            });
        }
        let mut fields = Map::new();
        fields.insert("newly_triggered".to_owned(), Value::Bool(newly_triggered));
        fields.insert(
            "revoked_grant_count".to_owned(),
            Value::Number(serde_json::Number::from(revoked_grant_count)),
        );
        fields.insert(
            "severed_stream_count".to_owned(),
            Value::Number(serde_json::Number::from(severed_stream_count)),
        );
        fields.insert(
            "elapsed_ms".to_owned(),
            Value::Number(serde_json::Number::from(elapsed_ms)),
        );
        emit_room_log(
            LogLevel::Warn,
            "room::kill_switch",
            "pty.kill_switch_triggered",
            LogContext::default(),
            fields,
        );
        KillSwitchReport {
            newly_triggered,
            revoked_grant_count,
            severed_stream_count,
            elapsed_ms,
        }
    }

    /// Atomically triggers the kill-switch: latches `triggered = true`, increments the
    /// cancellation generation to wake all active streams, revokes every grant in `grants`,
    /// and emits a `kill_switch_triggered` audit entry.
    ///
    /// Idempotent on repeated calls.
    #[must_use]
    pub fn trigger(
        &self,
        grants: &PtyGrantStore,
        audit: Option<&PtyAuditLogger>,
    ) -> KillSwitchReport {
        let started = Instant::now();
        let (newly_triggered, revoked_grant_count, severed_stream_count) =
            self.latch_and_revoke(grants);
        Self::finish_report(
            started,
            newly_triggered,
            revoked_grant_count,
            severed_stream_count,
            audit,
        )
    }

    /// Triggers the kill-switch and awaits active stream teardown (bounded by `timeout`,
    /// typically [`KILL_SWITCH_SLA`]), emitting the final teardown latency to `pty-audit.jsonl`.
    pub async fn trigger_and_wait(
        &self,
        grants: &PtyGrantStore,
        audit: Option<&PtyAuditLogger>,
        timeout: Duration,
    ) -> KillSwitchReport {
        let started = Instant::now();
        let (newly_triggered, revoked_grant_count, severed_stream_count) =
            self.latch_and_revoke(grants);

        let _ = tokio::time::timeout(timeout, async {
            while self.active_streams.load(Ordering::SeqCst) > 0 {
                let notified = self.stream_closed.notified();
                tokio::pin!(notified);
                // Register waiter BEFORE re-checking `active_streams` to prevent missed wakeups.
                notified.as_mut().enable();
                if self.active_streams.load(Ordering::SeqCst) == 0 {
                    break;
                }
                notified.await;
            }
        })
        .await;

        Self::finish_report(
            started,
            newly_triggered,
            revoked_grant_count,
            severed_stream_count,
            audit,
        )
    }

    /// Re-arms the kill-switch for a freshly started room session. Any streams from a prior
    /// generation remain permanently cancelled because `generation` only advances forward.
    pub fn reset(&self) {
        self.triggered.store(false, Ordering::SeqCst);
    }
}

impl Default for KillSwitch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;

    use owo_room_core::approval::ApprovalId;

    use crate::pty_grants::{PtyGrantRequest, PtyMode};

    #[tokio::test]
    async fn atomic_transition_idempotent_repeats_and_immediate_broadcast()
    -> Result<(), Box<dyn std::error::Error>> {
        let ks = Arc::new(KillSwitch::new());
        let grants = PtyGrantStore::new();
        let session = NonZeroU64::new(1).ok_or("non-zero")?;
        let apr = ApprovalId::parse("apr_55555555555555555555555555555555")?;
        let _ = grants.issue_grant(
            PtyGrantRequest {
                peer_id: "peer-1".to_owned(),
                mux_session_id: session,
                mode: PtyMode::Watch,
                ttl: Duration::from_secs(60),
                approval_id: apr,
                peer_label: None,
            },
            Instant::now(),
        )?;

        let mut guard1 = ks.register_stream()?;
        let mut guard2 = ks.register_stream()?;
        assert_eq!(ks.active_stream_count(), 2);

        let report1 = ks.trigger(&grants, None);
        assert!(report1.newly_triggered);
        assert_eq!(report1.revoked_grant_count, 1);
        assert_eq!(report1.severed_stream_count, 2);
        assert!(ks.is_triggered());

        // New streams rejected fail-closed while triggered.
        assert_eq!(ks.register_stream().err(), Some(KillSwitchError::Triggered));

        // Both active guards observe immediate cancellation.
        assert!(guard1.is_cancelled());
        assert!(guard2.is_cancelled());
        guard1.cancelled().await;
        guard2.cancelled().await;
        drop(guard1);
        drop(guard2);
        assert_eq!(ks.active_stream_count(), 0);

        // Repeated trigger is idempotent.
        let report2 = ks.trigger(&grants, None);
        assert!(!report2.newly_triggered);
        assert_eq!(report2.revoked_grant_count, 0);
        assert_eq!(report2.severed_stream_count, 0);

        // Reset allows fresh streams while previous generation stays cancelled.
        ks.reset();
        assert!(!ks.is_triggered());
        let guard3 = ks.register_stream()?;
        assert!(!guard3.is_cancelled());
        Ok(())
    }
}
