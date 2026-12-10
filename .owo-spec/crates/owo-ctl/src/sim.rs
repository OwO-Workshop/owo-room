//! Compile-time testability and simulation seams (`RULE-030` / `PROG-035`).
//!
//! Compiled ONLY under `#[cfg(any(test, feature = "sim"))]`; release builds contain zero sim symbols.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::CtlError;
use crate::peer::{CallerOrigin, VerifiedPeer};

/// Compile-time transport seam for deterministic in-memory protocol testing.
pub trait CtlTransport: Read + Write {}

impl<T: Read + Write> CtlTransport for T {}

/// Compile-time listener seam for deterministic in-memory accept loops.
pub trait CtlListener {
    type Stream: CtlTransport;

    /// Accepts the next simulated connection and its verified peer credentials.
    fn accept(&mut self) -> Result<(Self::Stream, VerifiedPeer), CtlError>;
}

/// Compile-time monotonic clock seam (replaces wall-clock sleeps in sim/tests).
pub trait Clock {
    /// Returns the current simulated monotonic timestamp in milliseconds.
    fn now_ms(&self) -> u64;

    /// Advances or sleeps by `duration`.
    fn sleep(&self, duration: Duration);
}

/// Compile-time peer authentication seam for injecting pass/fail auth verdicts.
pub trait PeerAuth {
    /// Evaluates peer credentials for a simulated peer identifier.
    fn verify(&self, peer_id: u64) -> Result<VerifiedPeer, CtlError>;
}

/// Deterministic simulated clock with zero wall-clock sleeps.
#[derive(Debug, Clone)]
pub struct SimClock {
    now_ms: Arc<Mutex<u64>>,
}

impl SimClock {
    /// Creates a new simulated clock starting at `initial_ms`.
    #[must_use]
    pub fn new(initial_ms: u64) -> Self {
        Self {
            now_ms: Arc::new(Mutex::new(initial_ms)),
        }
    }

    /// Advances the clock by `delta`.
    pub fn advance(&self, delta: Duration) {
        if let Ok(mut guard) = self.now_ms.lock() {
            let add = u64::try_from(delta.as_millis()).unwrap_or(u64::MAX);
            *guard = guard.saturating_add(add);
        }
    }
}

impl Clock for SimClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.lock().map(|g| *g).unwrap_or(0)
    }

    fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}

/// Deterministic peer authenticator returning a fixed verdict.
#[derive(Debug, Clone)]
pub struct SimPeerAuth {
    verdict: Result<VerifiedPeer, String>,
}

impl SimPeerAuth {
    /// Constructs an authenticator that accepts with `peer`.
    #[must_use]
    pub fn allow(peer: VerifiedPeer) -> Self {
        Self { verdict: Ok(peer) }
    }

    /// Constructs an authenticator that fails closed with `reason`.
    #[must_use]
    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            verdict: Err(reason.into()),
        }
    }

    /// Convenience helper building a valid synthetic [`VerifiedPeer`].
    #[must_use]
    pub fn synthetic_peer(uid: u32, pid: i32, origin: CallerOrigin) -> VerifiedPeer {
        VerifiedPeer {
            euid: uid,
            egid: uid,
            pid,
            pidversion: 1,
            audit_token: [uid, uid, uid, uid, uid, pid as u32, 0, 1],
            code_signing: None,
            origin,
        }
    }
}

impl PeerAuth for SimPeerAuth {
    fn verify(&self, _peer_id: u64) -> Result<VerifiedPeer, CtlError> {
        match &self.verdict {
            Ok(peer) => Ok(peer.clone()),
            Err(reason) => Err(CtlError::PeerAuth(reason.clone())),
        }
    }
}

/// One end of a full-duplex in-memory byte pipe implementing [`CtlTransport`].
#[derive(Debug, Clone)]
pub struct InMemoryTransport {
    rx: Arc<Mutex<VecDeque<u8>>>,
    tx: Arc<Mutex<VecDeque<u8>>>,
}

impl InMemoryTransport {
    /// Creates a connected pair of bidirectional in-memory transports.
    #[must_use]
    pub fn pair() -> (Self, Self) {
        let a_to_b = Arc::new(Mutex::new(VecDeque::new()));
        let b_to_a = Arc::new(Mutex::new(VecDeque::new()));
        let a = Self {
            rx: Arc::clone(&b_to_a),
            tx: Arc::clone(&a_to_b),
        };
        let b = Self {
            rx: a_to_b,
            tx: b_to_a,
        };
        (a, b)
    }
}

impl Read for InMemoryTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut guard = self
            .rx
            .lock()
            .map_err(|_| io::Error::other("in-memory rx lock poisoned"))?;
        let mut count = 0;
        for slot in buf.iter_mut() {
            match guard.pop_front() {
                Some(b) => {
                    *slot = b;
                    count += 1;
                }
                None => break,
            }
        }
        Ok(count)
    }
}

impl Write for InMemoryTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .tx
            .lock()
            .map_err(|_| io::Error::other("in-memory tx lock poisoned"))?;
        guard.extend(buf.iter().copied());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Deterministic in-memory listener queue implementing [`CtlListener`].
#[derive(Debug, Default)]
pub struct InMemoryListener {
    pending: VecDeque<(InMemoryTransport, VerifiedPeer)>,
}

impl InMemoryListener {
    /// Creates an empty in-memory listener.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a simulated client connection and returns the client-side transport.
    #[must_use]
    pub fn connect(&mut self, peer: VerifiedPeer) -> InMemoryTransport {
        let (client_end, server_end) = InMemoryTransport::pair();
        self.pending.push_back((server_end, peer));
        client_end
    }
}

impl CtlListener for InMemoryListener {
    type Stream = InMemoryTransport;

    fn accept(&mut self) -> Result<(Self::Stream, VerifiedPeer), CtlError> {
        self.pending
            .pop_front()
            .ok_or_else(|| CtlError::Timeout("no pending simulated connection".into()))
    }
}
