//! Reconnect state machine with seeded jittered exponential backoff (`250 ms`..`10 s`)
//! and `EVFILT_VNODE` socket-directory wake support.

use std::time::Duration;

use crate::io_poll::DirWatcher;

/// Configuration for jittered exponential backoff (`SPEC.md` §1: `250 ms`..`10 s`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffConfig {
    pub initial_ms: u64,
    pub max_ms: u64,
    /// Symmetric jitter percentage (`0..=50`, default `25` -> `+/- 25%`).
    pub jitter_pct: u8,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            initial_ms: 250,
            max_ms: 10_000,
            jitter_pct: 25,
        }
    }
}

/// Lifecycle state of a reconnecting `owo-ctl` client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReconnectState {
    Disconnected,
    WaitingBackoff { attempt: u32, delay: Duration },
    Connecting,
    Handshaking,
    Connected,
}

/// Deterministic seeded xorshift64* PRNG (zero external `rand` dependency).
#[derive(Debug, Clone)]
struct SeededRng {
    state: u64,
}

impl SeededRng {
    const fn new(seed: u64) -> Self {
        let non_zero = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: non_zero }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Pure, deterministic reconnect state machine with seeded jittered exponential backoff.
#[derive(Debug, Clone)]
pub struct ReconnectMachine {
    config: BackoffConfig,
    rng: SeededRng,
    state: ReconnectState,
    attempt: u32,
}

impl ReconnectMachine {
    /// Creates a new reconnect machine with an explicit PRNG seed for deterministic replay.
    #[must_use]
    pub const fn new(config: BackoffConfig, seed: u64) -> Self {
        Self {
            config,
            rng: SeededRng::new(seed),
            state: ReconnectState::Disconnected,
            attempt: 0,
        }
    }

    /// Returns the current [`ReconnectState`].
    #[must_use]
    pub const fn state(&self) -> ReconnectState {
        self.state
    }

    /// Returns the number of failed consecutive attempts since the last successful connection.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Transitions into `Connecting`.
    pub fn on_connect_start(&mut self) {
        self.state = ReconnectState::Connecting;
    }

    /// Transitions into `Handshaking` after TCP/UDS transport connect succeeds.
    pub fn on_transport_connected(&mut self) {
        self.state = ReconnectState::Handshaking;
    }

    /// Resets backoff attempt counter and transitions into `Connected` after `hello` succeeds.
    pub fn on_handshake_complete(&mut self) {
        self.attempt = 0;
        self.state = ReconnectState::Connected;
    }

    /// Records a connection/handshake failure or disconnect and returns the next jittered delay.
    pub fn on_failure(&mut self) -> Duration {
        let shift = self.attempt.min(16);
        let exp = self
            .config
            .initial_ms
            .saturating_mul(1u64.checked_shl(shift).unwrap_or(u64::MAX));
        let base_ms = exp.min(self.config.max_ms).max(1);
        self.attempt = self.attempt.saturating_add(1);

        let jitter_pct = u64::from(self.config.jitter_pct.min(50));
        let jittered_ms = if jitter_pct == 0 {
            base_ms
        } else {
            let span = base_ms.saturating_mul(jitter_pct) / 100;
            if span == 0 {
                base_ms
            } else {
                let sample = self.rng.next_u64() % (span.saturating_mul(2).saturating_add(1));
                base_ms.saturating_sub(span).saturating_add(sample)
            }
        };

        let delay = Duration::from_millis(jittered_ms.clamp(1, self.config.max_ms));
        self.state = ReconnectState::WaitingBackoff {
            attempt: self.attempt,
            delay,
        };
        delay
    }

    /// Called when an `EVFILT_VNODE` directory change signals `owod.sock` may have appeared;
    /// cancels the remaining backoff sleep and moves back to `Disconnected` for immediate retry.
    pub fn on_dir_event(&mut self) {
        if matches!(self.state, ReconnectState::WaitingBackoff { .. }) {
            self.state = ReconnectState::Disconnected;
        }
    }

    /// Waits for either the current backoff delay or a `DirWatcher` (`EVFILT_VNODE`) socket-dir event.
    ///
    /// Returns `true` if woken early by a directory event, `false` if the backoff timer elapsed.
    pub fn wait_or_dir_event(&mut self, watcher: Option<&mut DirWatcher>) -> bool {
        let delay = match self.state {
            ReconnectState::WaitingBackoff { delay, .. } => delay,
            _ => return false,
        };
        if let Some(dir_watcher) = watcher {
            match dir_watcher.wait_change(delay) {
                Ok(true) => {
                    self.on_dir_event();
                    return true;
                }
                Ok(false) | Err(_) => {
                    self.state = ReconnectState::Disconnected;
                    return false;
                }
            }
        }
        std::thread::sleep(delay);
        self.state = ReconnectState::Disconnected;
        false
    }
}
