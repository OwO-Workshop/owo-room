//! Per-IP token-bucket rate limiter (`10/60s`, burst `5`, `4096`-entry LRU cap),
//! loopback-only `X-Forwarded-For` extraction, and global `32`-socket concurrency cap.

use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use lru::LruCache;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Sustained per-IP request allowance per 60-second window.
pub const RATE_LIMIT_REQUESTS_PER_WINDOW: u32 = 10;

/// Rate-limit refill window duration (`60s`).
pub const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// Initial and maximum burst allowance per IP (`5` requests).
pub const RATE_LIMIT_BURST: u32 = 5;

/// Maximum distinct IPs tracked in the LRU table before evicting least-recently-used entries.
pub const MAX_TRACKED_IPS: usize = 4096;

/// Global cap on simultaneous active sockets served by the ephemeral guest listener.
pub const MAX_CONCURRENT_SOCKETS: usize = 32;

/// Controls whether `X-Forwarded-For` is trusted for client-IP extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIpPolicy {
    /// Bound to loopback behind trusted Tailscale Funnel/Serve: honor `X-Forwarded-For`
    /// only when the direct peer socket is loopback.
    TrustedLoopbackProxy,
    /// Direct `--lan` mode: ignore `X-Forwarded-For` and always use the peer socket IP.
    DirectPeerOnly,
}

/// Extracts the effective client IP for rate limiting under the active [`ClientIpPolicy`].
///
/// Behind a trusted loopback reverse proxy (Tailscale Funnel/Serve), reads strictly the
/// rightmost comma-delimited entry of the last `X-Forwarded-For` header line (falling back
/// fail-closed to `peer_ip` if invalid) so remote clients cannot spoof earlier headers or
/// entries. In `--lan` mode (`DirectPeerOnly`), `X-Forwarded-For` is completely ignored.
#[must_use]
pub fn extract_client_ip(peer_ip: IpAddr, headers: &HeaderMap, policy: ClientIpPolicy) -> IpAddr {
    if policy == ClientIpPolicy::DirectPeerOnly || !peer_ip.is_loopback() {
        return peer_ip;
    }

    let Some(header_val) = headers.get_all("x-forwarded-for").iter().next_back() else {
        return peer_ip;
    };
    let Ok(raw) = header_val.to_str() else {
        return peer_ip;
    };
    let Some(rightmost) = raw.rsplit(',').next() else {
        return peer_ip;
    };
    rightmost.trim().parse::<IpAddr>().unwrap_or(peer_ip)
}

/// Converts a retry wait duration into a whole-second `Retry-After` header value (`>= 1`).
#[must_use]
pub const fn retry_after_secs(wait: Duration) -> u64 {
    let secs = wait.as_secs();
    if secs == 0 { 1 } else { secs }
}

#[derive(Debug, Clone, Copy)]
struct TokenBucket {
    /// Scaled token units where `1 token == scale` (window duration in nanoseconds).
    units: u128,
    last_refill: Instant,
}

/// Configuration for [`RateLimiter`].
#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// Requests allowed per `window` (default `10`).
    pub requests_per_window: u32,
    /// Refill window (default `60s`).
    pub window: Duration,
    /// Maximum burst tokens (default `5`).
    pub burst: u32,
    /// Maximum tracked IP buckets in the LRU cache (default `4096`).
    pub max_tracked_ips: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            requests_per_window: RATE_LIMIT_REQUESTS_PER_WINDOW,
            window: RATE_LIMIT_WINDOW,
            burst: RATE_LIMIT_BURST,
            max_tracked_ips: MAX_TRACKED_IPS,
        }
    }
}

/// Thread-safe, memory-bounded per-IP token-bucket rate limiter using exact integer math.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    buckets: Arc<Mutex<LruCache<IpAddr, TokenBucket>>>,
    /// One whole token in scaled units (`window.as_nanos().max(1)`).
    scale: u128,
    /// Maximum bucket capacity in scaled units (`burst * scale`).
    capacity: u128,
    /// Units added per elapsed nanosecond (`requests_per_window`).
    rate_per_ns: u128,
}

impl RateLimiter {
    /// Creates a rate limiter with the default `10/60s`, burst `5`, `4096`-entry LRU config.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(RateLimitConfig::default())
    }

    /// Creates a rate limiter with an explicit [`RateLimitConfig`].
    #[must_use]
    pub fn with_config(cfg: RateLimitConfig) -> Self {
        let cap = NonZeroUsize::new(cfg.max_tracked_ips).unwrap_or(NonZeroUsize::MIN);
        let scale = cfg.window.as_nanos().max(1);
        let burst = u128::from(cfg.burst.max(1));
        let capacity = burst.saturating_mul(scale);
        let rate_per_ns = u128::from(cfg.requests_per_window.max(1));
        Self {
            buckets: Arc::new(Mutex::new(LruCache::new(cap))),
            scale,
            capacity,
            rate_per_ns,
        }
    }

    /// Checks and consumes 1 token for `ip` at the current wall-clock instant.
    pub fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        self.check_at(ip, Instant::now())
    }

    /// Checks and consumes 1 token for `ip` at an explicit `now` instant (deterministic for tests).
    pub fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let Ok(mut cache) = self.buckets.lock() else {
            // Fail closed if mutex is poisoned.
            return Err(Duration::from_secs(1));
        };

        let bucket = match cache.get_mut(&ip) {
            Some(existing) => {
                if now > existing.last_refill {
                    let elapsed_ns = now.duration_since(existing.last_refill).as_nanos();
                    let added = elapsed_ns.saturating_mul(self.rate_per_ns);
                    existing.units = existing.units.saturating_add(added).min(self.capacity);
                    existing.last_refill = now;
                }
                existing
            }
            None => {
                cache.put(
                    ip,
                    TokenBucket {
                        units: self.capacity,
                        last_refill: now,
                    },
                );
                let Some(inserted) = cache.get_mut(&ip) else {
                    return Err(Duration::from_secs(1));
                };
                inserted
            }
        };

        if bucket.units >= self.scale {
            bucket.units -= self.scale;
            Ok(())
        } else {
            let deficit = self.scale - bucket.units;
            let wait_ns = deficit.div_ceil(self.rate_per_ns);
            let wait_secs = wait_ns.div_ceil(1_000_000_000).max(1);
            let wait_secs_u64 = u64::try_from(wait_secs).unwrap_or(u64::MAX);
            Err(Duration::from_secs(wait_secs_u64))
        }
    }

    /// Returns the number of currently tracked IPs in the LRU table.
    #[must_use]
    pub fn tracked_ips(&self) -> usize {
        self.buckets.lock().map(|c| c.len()).unwrap_or(0)
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Global concurrent socket cap (`MAX_CONCURRENT_SOCKETS = 32`).
#[derive(Debug, Clone)]
pub struct SocketCap {
    sem: Arc<Semaphore>,
    max: usize,
}

impl SocketCap {
    /// Creates a global socket cap with the default `32`-socket limit.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max(MAX_CONCURRENT_SOCKETS)
    }

    /// Creates a global socket cap with a custom maximum limit.
    #[must_use]
    pub fn with_max(max: usize) -> Self {
        Self {
            sem: Arc::new(Semaphore::new(max)),
            max,
        }
    }

    /// Attempts to acquire a socket slot without blocking.
    ///
    /// Returns `Err(Duration)` (`Retry-After`) when the cap is full.
    pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit, Duration> {
        Arc::clone(&self.sem)
            .try_acquire_owned()
            .map_err(|_| Duration::from_secs(1))
    }

    /// Returns the number of currently active sockets.
    #[must_use]
    pub fn active_sockets(&self) -> usize {
        self.max.saturating_sub(self.sem.available_permits())
    }

    /// Returns the configured maximum concurrent sockets.
    #[must_use]
    pub const fn max_sockets(&self) -> usize {
        self.max
    }
}

impl Default for SocketCap {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn token_bucket_burst_refill_and_retry_after() {
        let limiter = RateLimiter::new();
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        let t0 = Instant::now();

        // Burst of 5 succeeds immediately
        for _ in 0..RATE_LIMIT_BURST {
            assert!(limiter.check_at(ip, t0).is_ok());
        }

        // 6th request rejected with Retry-After ~6s (10 req / 60s = 1 token per 6s)
        let denied = limiter.check_at(ip, t0);
        assert!(denied.is_err());
        if let Err(wait) = denied {
            assert_eq!(retry_after_secs(wait), 6);
        }

        // After 5s, still denied
        assert!(limiter.check_at(ip, t0 + Duration::from_secs(5)).is_err());

        // After 6s, 1 token refilled
        assert!(limiter.check_at(ip, t0 + Duration::from_secs(6)).is_ok());
        // Immediately after consuming it, denied again
        assert!(limiter.check_at(ip, t0 + Duration::from_secs(6)).is_err());

        // After 60s, full burst (5) is available again (capped at burst, not 10)
        let t_later = t0 + Duration::from_secs(66);
        for _ in 0..RATE_LIMIT_BURST {
            assert!(limiter.check_at(ip, t_later).is_ok());
        }
        assert!(limiter.check_at(ip, t_later).is_err());
    }

    #[test]
    fn lru_evicts_beyond_4096_distinct_ips() {
        let limiter = RateLimiter::new();
        let t0 = Instant::now();
        for i in 0..(MAX_TRACKED_IPS + 1) {
            let octets = (i as u32).to_be_bytes();
            let ip = IpAddr::V4(Ipv4Addr::new(10, octets[1], octets[2], octets[3]));
            assert!(limiter.check_at(ip, t0).is_ok());
        }
        assert_eq!(limiter.tracked_ips(), MAX_TRACKED_IPS);
    }

    #[test]
    fn global_socket_cap_enforces_32_concurrent_sockets() {
        let cap = SocketCap::new();
        assert_eq!(cap.max_sockets(), 32);
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_SOCKETS {
            assert!(cap.try_acquire().map(|p| permits.push(p)).is_ok());
        }
        assert_eq!(cap.active_sockets(), 32);
        assert!(cap.try_acquire().is_err());

        let _ = permits.pop();
        assert_eq!(cap.active_sockets(), 31);
        assert!(cap.try_acquire().is_ok());
    }

    #[test]
    fn client_ip_extraction_honors_xff_only_behind_loopback_proxy()
    -> Result<(), axum::http::header::InvalidHeaderValue> {
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let lan_peer = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_str("198.51.100.1, 203.0.113.99")?,
        );

        // Trusted loopback proxy uses rightmost valid XFF entry (anti-spoof)
        assert_eq!(
            extract_client_ip(loopback, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 99))
        );

        // Multiple XFF header lines: last header line wins (anti-spoof)
        headers.append("x-forwarded-for", HeaderValue::from_str("203.0.113.200")?);
        assert_eq!(
            extract_client_ip(loopback, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 200))
        );

        // Trailing garbage fails closed to peer IP (does not fall back to earlier spoofed IP)
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_str("198.51.100.1, garbage")?,
        );
        assert_eq!(
            extract_client_ip(loopback, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            loopback
        );

        // Non-loopback peer ignores XFF even under TrustedLoopbackProxy
        assert_eq!(
            extract_client_ip(lan_peer, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            lan_peer
        );

        // --lan mode (DirectPeerOnly) always ignores XFF even if peer is loopback
        assert_eq!(
            extract_client_ip(loopback, &headers, ClientIpPolicy::DirectPeerOnly),
            loopback
        );
        assert_eq!(
            extract_client_ip(lan_peer, &headers, ClientIpPolicy::DirectPeerOnly),
            lan_peer
        );

        // Malformed XFF falls back safely to peer IP
        headers.insert("x-forwarded-for", HeaderValue::from_str("not-an-ip")?);
        assert_eq!(
            extract_client_ip(loopback, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            loopback
        );

        // IPv6 loopback also works
        let v6_lo = IpAddr::V6(Ipv6Addr::LOCALHOST);
        headers.insert("x-forwarded-for", HeaderValue::from_str("2001:db8::7")?);
        assert_eq!(
            extract_client_ip(v6_lo, &headers, ClientIpPolicy::TrustedLoopbackProxy),
            IpAddr::V6("2001:db8::7".parse().unwrap_or(Ipv6Addr::LOCALHOST))
        );
        Ok(())
    }

    #[test]
    fn fuzz_high_cardinality_ip_and_xff_flood_stays_bounded() {
        let limiter = RateLimiter::new();
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let t0 = Instant::now();
        for i in 0..10_000u32 {
            let b = i.to_be_bytes();
            let ip_str = format!("198.51.{}.{}", b[2], b[3]);
            let mut headers = HeaderMap::new();
            if let Ok(val) = HeaderValue::from_str(&ip_str) {
                headers.insert("x-forwarded-for", val);
            }
            let ip = extract_client_ip(loopback, &headers, ClientIpPolicy::TrustedLoopbackProxy);
            let _ = limiter.check_at(ip, t0);
        }
        assert!(limiter.tracked_ips() <= MAX_TRACKED_IPS);
    }
}
