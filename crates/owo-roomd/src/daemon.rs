//! Daemon concurrency, QoS, and active-call lifecycle primitives for `libexec/owo-roomd`.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

/// Zero-idle-CPU `tokio::signal` waiter for `SIGTERM` and `SIGINT`.
pub struct SignalWatcher {
    stop_tx: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl SignalWatcher {
    /// Installs `SIGTERM` and `SIGINT` handlers via `tokio::signal` and sets `shutdown` on receipt.
    pub fn start(shutdown: Arc<AtomicBool>) -> io::Result<Self> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let handle = thread::Builder::new()
            .name("owo-room-signal".to_owned())
            .spawn(move || {
                let _ = set_current_thread_utility_qos();
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_io()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                rt.block_on(async move {
                    let mut sigterm = match signal(SignalKind::terminate()) {
                        Ok(s) => s,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };
                    let mut sigint = match signal(SignalKind::interrupt()) {
                        Ok(s) => s,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));

                    tokio::select! {
                        _ = sigterm.recv() => {
                            shutdown.store(true, Ordering::Release);
                        }
                        _ = sigint.recv() => {
                            shutdown.store(true, Ordering::Release);
                        }
                        _ = stop_rx => {}
                    }
                });
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_tx: Some(stop_tx),
                handle: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(io::Error::other(
                    "signal watcher thread exited before ready",
                ))
            }
        }
    }

    /// Wakes the signal waiter and joins the signal thread cleanly.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SignalWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Maximum concurrent `control.sock` client connections served simultaneously.
pub const MAX_CONNECTIONS: usize = 16;

/// Per-connection read/write I/O timeout on `control.sock`.
pub const CONNECTION_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Counts live `control.sock` connections against a fixed cap (`MAX_CONNECTIONS = 16`).
#[derive(Debug, Clone)]
pub struct ConnectionGate {
    active: Arc<AtomicUsize>,
    max: usize,
}

/// RAII permit held for the lifetime of a single accepted connection; releases its slot on drop.
#[derive(Debug)]
pub struct ConnectionPermit(Arc<AtomicUsize>);

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ConnectionGate {
    /// Creates a gate with zero active connections and a cap of `max`.
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            max,
        }
    }

    /// Creates a gate using the default [`MAX_CONNECTIONS`] (`16`) cap.
    #[must_use]
    pub fn default_cap() -> Self {
        Self::new(MAX_CONNECTIONS)
    }

    /// Attempts to acquire a connection slot without blocking.
    ///
    /// Returns `None` when `max` connections are already active.
    #[must_use]
    pub fn try_enter(&self) -> Option<ConnectionPermit> {
        let mut current = self.active.load(Ordering::Acquire);
        while current < self.max {
            match self.active.compare_exchange(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(ConnectionPermit(Arc::clone(&self.active))),
                Err(seen) => current = seen,
            }
        }
        None
    }

    /// Returns the number of currently active connections.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Returns the configured maximum connection cap.
    #[must_use]
    pub const fn max_connections(&self) -> usize {
        self.max
    }
}

/// Tracks active room call sessions so `update.prepare` / `update.drain` never tears down
/// a live call unless `force: true` is explicitly supplied.
#[derive(Debug, Clone, Default)]
pub struct SessionGuard {
    active_calls: Arc<AtomicUsize>,
}

/// RAII guard for a single active call session; decrements the counter on drop (including unwind).
#[derive(Debug)]
pub struct ActiveCallPermit(Arc<AtomicUsize>);

impl Drop for ActiveCallPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl SessionGuard {
    /// Creates a new idle [`SessionGuard`] with zero active calls.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Marks a call session active and returns an RAII permit that clears it on drop.
    #[must_use]
    pub fn enter_call(&self) -> ActiveCallPermit {
        self.active_calls.fetch_add(1, Ordering::AcqRel);
        ActiveCallPermit(Arc::clone(&self.active_calls))
    }

    /// Returns `true` when at least one room call is currently active.
    #[must_use]
    pub fn has_active_call(&self) -> bool {
        self.active_calls.load(Ordering::Acquire) > 0
    }

    /// Returns the number of currently active calls.
    #[must_use]
    pub fn active_calls(&self) -> usize {
        self.active_calls.load(Ordering::Acquire)
    }
}

/// Marks the current thread as `QOS_CLASS_UTILITY` so macOS schedules background daemon work
/// onto Apple Silicon Efficiency cores.
pub fn set_current_thread_utility_qos() -> io::Result<()> {
    // SAFETY: `pthread_set_qos_class_self_np` operates only on the calling thread and takes
    // plain scalar arguments (`QOS_CLASS_UTILITY` and relative priority `0`).
    let rc =
        unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{RefUnwindSafe, UnwindSafe};
    use std::thread;

    fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}

    #[test]
    fn connection_gate_caps_at_16_and_restores_on_drop() {
        let gate = ConnectionGate::default_cap();
        assert_eq!(gate.max_connections(), 16);
        assert_eq!(gate.active_count(), 0);

        let mut permits = Vec::with_capacity(MAX_CONNECTIONS);
        for expected in 1..=MAX_CONNECTIONS {
            let permit = gate.try_enter();
            assert!(permit.is_some(), "permit {expected} should succeed");
            if let Some(p) = permit {
                permits.push(p);
            }
            assert_eq!(gate.active_count(), expected);
        }

        // 17th acquisition must be rejected while 16 permits are held.
        assert!(gate.try_enter().is_none());
        assert_eq!(gate.active_count(), MAX_CONNECTIONS);

        // Releasing one permit restores capacity immediately.
        let _ = permits.pop();
        assert_eq!(gate.active_count(), MAX_CONNECTIONS - 1);

        let reacquired = gate.try_enter();
        assert!(reacquired.is_some());
        assert_eq!(gate.active_count(), MAX_CONNECTIONS);

        drop(reacquired);
        drop(permits);
        assert_eq!(gate.active_count(), 0);
    }

    #[test]
    fn session_guard_tracks_concurrent_calls_and_drop_cleanup() -> Result<(), String> {
        assert_unwind_safe::<SessionGuard>();
        assert_unwind_safe::<ActiveCallPermit>();

        let guard = SessionGuard::new();
        assert!(!guard.has_active_call());
        assert_eq!(guard.active_calls(), 0);

        // Verify RAII cleanup on early error return.
        let early_err = |g: &SessionGuard| -> Result<(), &'static str> {
            let _permit = g.enter_call();
            assert!(g.has_active_call());
            assert_eq!(g.active_calls(), 1);
            Err("simulated_abort")
        };
        assert_eq!(early_err(&guard), Err("simulated_abort"));
        assert!(!guard.has_active_call());
        assert_eq!(guard.active_calls(), 0);

        // Verify concurrent acquisitions across threads toggle accurately.
        let p1 = guard.enter_call();
        assert!(guard.has_active_call());
        assert_eq!(guard.active_calls(), 1);

        let g2 = guard.clone();
        let handle = thread::spawn(move || {
            let _p2 = g2.enter_call();
            assert!(g2.has_active_call());
            assert_eq!(g2.active_calls(), 2);
        });
        handle
            .join()
            .map_err(|_| "worker thread failed".to_owned())?;

        assert!(guard.has_active_call());
        assert_eq!(guard.active_calls(), 1);

        drop(p1);
        assert!(!guard.has_active_call());
        assert_eq!(guard.active_calls(), 0);
        Ok(())
    }

    fn current_thread_qos() -> io::Result<(libc::qos_class_t, libc::c_int)> {
        let mut qos = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut rel_prio: libc::c_int = -1;
        // SAFETY: `pthread_self()` returns the calling thread handle; `qos` and `rel_prio`
        // are valid, aligned stack pointers written by `pthread_get_qos_class_np`.
        let rc = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut qos, &mut rel_prio)
        };
        if rc == 0 {
            Ok((qos, rel_prio))
        } else {
            Err(io::Error::from_raw_os_error(rc))
        }
    }

    #[test]
    fn set_current_thread_utility_qos_applies_to_spawned_worker() -> Result<(), String> {
        let handle = thread::spawn(|| -> Result<(), String> {
            set_current_thread_utility_qos().map_err(|e| e.to_string())?;
            let (after_qos, rel_prio) = current_thread_qos().map_err(|e| e.to_string())?;
            if !matches!(after_qos, libc::qos_class_t::QOS_CLASS_UTILITY) {
                return Err(format!("expected QOS_CLASS_UTILITY, got {after_qos:?}"));
            }
            if rel_prio != 0 {
                return Err(format!("expected relative priority 0, got {rel_prio}"));
            }
            Ok(())
        });
        handle
            .join()
            .map_err(|_| "worker thread panicked".to_owned())?
    }
}
