# `owo-ctl/v1` & `owod` — 4-Tier Verification & Chaos/Fuzzing Test Matrix

**Status:** Normative (v1)  
**Policy Basis:** `RULE-030` (4 Test Tiers: Unit -> Integration -> Simulation -> Agent Fuzzing), `CHARTER.md` Pillars 1, 2, 3, 5, and 6  
**Wire Protocol:** [`SPEC.md`](SPEC.md)  
**Hub Daemon:** [`OWOD.md`](OWOD.md)  
**Migration Plan:** [`MIGRATION.md`](MIGRATION.md)  
**Shared Crate:** [`crates/owo-ctl`](../../../crates/owo-ctl/src/lib.rs) (`#[cfg(any(test, feature = "sim"))]` seams in [`crates/owo-ctl/src/sim.rs`](../../../crates/owo-ctl/src/sim.rs))

---

## 1. Testability Seams & Build-Time Isolation (`RULE-030` / `PROG-035` / `PROG-045`)

All `owo-ctl/v1` and `owod` verification relies on compile-time seams defined in [`crates/owo-ctl/src/sim.rs`](../../../crates/owo-ctl/src/sim.rs) so the exact production codec, handshake negotiator, router, fan-out queues, and reconnect state machine execute unchanged in deterministic simulations:

| Seam / Type (`owo_ctl`) | Module | Role | Production Impl | Simulation Impl (`#[cfg(any(test, feature = "sim"))]`) |
|---|---|---|---|---|
| `CtlTransport` (`Read + Write`) | `sim` | Full-duplex byte stream | `std::os::unix::net::UnixStream` (with `SO_NOSIGPIPE = 1`) | `InMemoryTransport` (controllable chunking, latency, EOF/RST, `WouldBlock`) |
| `CtlListener` | `sim` | Accept loop returning `(Stream, VerifiedPeer)` | `CtlUnixListener` (`0700` dir, `0600` sock, `.owod.lock` `flock`) | `InMemoryListener` (deterministic queue + fault injection) |
| `Clock` (`now_ms`, `sleep`) | `sim` | Monotonic time & deadlines | System monotonic clock / `kqueue` timers | `SimClock` (zero wall-clock sleeps, instant `advance(Duration)`) |
| `PeerAuth` (`verify`) | `sim` | Kernel + code-signing peer verification | `verify_peer_with_policy` (`getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` + `LOCAL_PEERPID`) | `SimPeerAuth` (`allow(VerifiedPeer)` / `deny(reason)` / `synthetic_peer`) |
| `ReconnectMachine` + `BackoffConfig` | `reconnect` | Seeded xorshift64* jittered exponential backoff (`250 ms`..`10 s`) + `DirWatcher` (`EVFILT_VNODE`) | Live `DirWatcher` + wall sleep | Pure state transitions (`on_failure`, `on_dir_event`) with explicit `seed: u64` |

### Normative Build-Time Isolation & Zero-Async Rules
1. **Zero runtime sim flags (`PROG-045`):** `owo_ctl::sim` and any `owod-sim` harness MUST be gated strictly behind `#[cfg(any(test, feature = "sim"))]` (or a test-only binary target). Shipping binaries (`owod`, `owo`, product apps) MUST compile with default features (`sim` disabled) and contain **zero** sim symbols.
2. **Zero banned async/HTTP crates (`CHARTER.md` Pillar 3):** `cargo tree --locked` MUST contain zero instances of `tokio`, `mio`, `async-std`, `smol`, `socket2`, `h2`, `tonic`, `hyper`, or `http`.
3. **Zero panic/unwrap in crate code (`RULE-025`):** `crates/owo-ctl/Cargo.toml` enforces `clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`, and `clippy::panic = "deny"`.

---

## 2. 4-Tier Verification & Chaos Matrix Overview

| Tier | Cadence & Budget | Harness / Environment | Primary Focus | Exit Criteria |
|---|---|---|---|---|
| **Tier 1 — Unit** (`PROG-005`) | Every save (`cargo test --lib --locked`, `< 100 ms`) | Pure in-memory, 0 syscalls, 0 UDS, `SimClock`, seeded `ReconnectMachine` | Framing boundaries, JSON depth `64`, version negotiation, ID parity, `SUN_LEN <= 103`, backoff math, golden fixtures | Exact typed `CtlError` / `ErrorCode` + unchanged state on failure; both sides of every boundary tested; 100% golden fixture pass |
| **Tier 2 — Integration** (`PROG-006`) | Every PR (`cargo test --workspace --locked`) | Real `owod` + real macOS `AF_UNIX` in `0700` `ShortTempDir` (`< 55` B, never `/tmp`) + `STALE_SOCKET_SPAWN_GUARD` | Kernel peer auth (`getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` + PTY ancestry), multi-product `abilities.get` & `command.invoke`, Pillar 5 approvals, live `theme.set`/`config.changed`, `ErrorCode::SlowConsumer` eviction, Pillar 1 standalone fallback, Tier 3 drift replay | Real kernel perms verified (`0700`/`0600`, non-symlink); zero leaked sockets/dirs; `0` drift vs Tier 3 sim transcripts |
| **Tier 3 — Simulation** (`PROG-007`) | Saved seeds every PR; `1,000`-seed nightly / pre-release soak | `#[cfg(any(test, feature = "sim"))]` over `CtlTransport` / `CtlListener` / `Clock` / `PeerAuth` | Deterministic seeded chaos: `owod` restart storms, half-open sockets, concurrent fan-out races, 20-client thundering herd, graceful drain during in-flight RPCs | Mandatory calm phase + all 6 post-calm invariants hold; exact replay from `(seed, commit)`; CI gate asserts `0` sim symbols in release builds |
| **Tier 4 — Agent Fuzzing** (`PROG-008`) | Pre-release & daily (`agent-fuzzing` skill) | Machine-readable `--json` agent entry points (`PROG-010`..`013`) + adversarial UDS client | Garbage bytes, `0xFFFFFFFF` pre-alloc OOM probes, slowloris partial frames, `service_id` spoofing, event/RPC flooding, symlink/permission races, `RULE-036` secret canary oracle | Zero panics, hangs, OOMs, auth bypasses, secret leaks, or broken invariants; every finding shrunk to a permanent Tier 1/2/3 regression test |

---

## 3. Detailed Tier Specifications

### 3.1 Tier 1 — Unit Tests (Every Save, Pure In-Memory)

Must execute with zero filesystem/socket syscalls and zero wall-clock sleeps:

1. **Wire Framing Boundaries (`codec.rs` — `encode_frame`, `decode_frame`, `FrameDecoder`, `validate_frame_len`):**
   - `len == 0` -> `Err(CtlError::InvalidFrame(_))` (`ErrorCode::InvalidFrame`).
   - `len == MAX_FRAME_BYTES - 1` (`262_143` B) and `len == MAX_FRAME_BYTES` (`262_144` B) -> `Ok`.
   - `len == MAX_FRAME_BYTES + 1` (`262_145` B) and `len == u32::MAX` (`0xFFFF_FFFF`) -> `Err(CtlError::FrameTooLarge { .. })` (`ErrorCode::FrameTooLarge`) **before allocating** the payload buffer.
   - Legacy NDJSON cross-talk: raw `{"jsonrpc":"2.0",...}\n` starts with `0x7B` -> decoded `u32 BE >= 0x7B00_0000` -> rejected immediately with `CtlError::FrameTooLarge` before allocation.
   - Truncated header (`< 4` B), truncated body (EOF mid-frame), trailing `\n` or `\r`, and trailing garbage bytes after JSON root -> `Err(CtlError::InvalidFrame(_))`.
   - Split-chunk incremental reads (`1` byte at a time) and coalesced multi-frame buffers through `FrameDecoder::push` + `FrameDecoder::next_frame` -> identical decoded `Envelope`s; bounded buffer cap prevents unbounded memory growth.
   - Invalid UTF-8 sequences -> `Err(CtlError::InvalidUtf8(_))` (`ErrorCode::InvalidUtf8`).
2. **JSON Nesting Depth (`check_json_depth`):**
   - Depth `64` (`MAX_JSON_DEPTH`) -> `Ok`; depth `65` -> `Err(CtlError::JsonDepthExceeded { max_depth: 64 })` (`ErrorCode::JsonDepthExceeded`) **before** invoking `serde_json`.
   - Escaped quotes and `{`/`[` characters inside JSON string literals MUST NOT increment depth.
3. **Version Negotiation & Handshake (`server.rs` — `negotiate_hello`, `CtlServerSession`):**
   - Exact `2.0.0` <-> `2.0.0` -> `Ok(negotiated_protocol_version = 2.0.0, protocol_compat = current)` and `negotiated_max_frame_bytes = min(client, 262_144)` (`>= MIN_NEGOTIATED_FRAME_BYTES`).
   - Forward-compatible minor extension (`2.0.0` <-> `2.1.0` with unknown optional fields on evolving payloads) vs strict incompatible major (`1.0.0`, `3.0.0`) -> `Err(CtlError::UnsupportedVersion(UnsupportedVersionData))` (`ErrorCode::UnsupportedVersion` + structured `error.data`); opt-in `allow_legacy_v1 = true` dual-accept bridge tags integer `1` peers as `legacy_v1` (`1.0.0-legacy`).
   - Any non-`hello` frame sent as frame #1 -> `Err(CtlError::HandshakeRequired)` (`ErrorCode::HandshakeRequired`).
4. **Envelope Correlation IDs & Parity (`model.rs`, `client.rs`, `server.rs`):**
   - Client-initiated `req.id` is odd (`1, 3, 5, ...`); daemon-initiated `req.id` is even (`2, 4, 6, ...`); `id == 0` rejected (`ErrorCode::InvalidFrame`).
   - `notify`, `ping`, `pong` carrying an `id` field -> rejected.
   - Interleaved server-push `notify` frames arriving while a `req` is in flight MUST NOT corrupt correlation matching; unmatched/duplicate `res.id` fails cleanly without mutating state.
   - Stable `ErrorCode` round-trip (`SCREAMING_SNAKE_CASE`), `ErrorObject::validate` (`message` `1..=1024` B, `is_valid_approval_id` `^apr_[0-9a-f]{16,64}$`), and `event.emit` payload cap `MAX_EVENT_PAYLOAD_BYTES` (`4_096` B).
5. **`SUN_LEN` Socket Path Validation (`transport.rs` — `validate_socket_path`, `resolve_socket_path_with`):**
   - `103` UTF-8 bytes (`MAX_SUN_PATH_BYTES`) -> `Ok`; `104` UTF-8 bytes -> `Err(CtlError::InvalidPath { .. })`.
   - Empty path, embedded NUL (`0x00`), control bytes (`0x01..0x1F`), and `..` parent traversal -> `Err(CtlError::InvalidPath { .. })`.
   - Resolution precedence: `$OWO_CTL_SOCK` -> `$OWO_RUNTIME_DIR/owod.sock` -> `~/Library/Application Support/owo/owod.sock` -> `<_CS_DARWIN_USER_TEMP_DIR>/owo/owod.sock` fallback when `$HOME` exceeds `61` bytes.
6. **Seeded Backoff & Jitter Math (`reconnect.rs` — `ReconnectMachine`, `BackoffConfig`):**
   - Same `seed: u64` produces bit-for-bit identical delay sequences; different seeds diverge.
   - Delays remain strictly clamped inside `[1 ms, BackoffConfig::max_ms]` (`250 ms`..`10_000 ms`, `+/- 25%` jitter) across `attempt = 0..100` with checked/saturating arithmetic (zero overflow).
   - `on_dir_event()` cancels `WaitingBackoff` immediately to `Disconnected`; `on_handshake_complete()` resets `attempt == 0`.
7. **Golden Conformance Fixtures:**
   - Both Rust (`crates/owo-ctl`) and Swift (`owo-macros/tests/tests.swift`) validate every vector in `protocols/owo-ctl/v1/fixtures/valid-frames.json` (exact `frame_hex` + round-trip) and `invalid-frames.json` (exact expected error code).
8. **Centralized Update Model Boundaries (`model.rs` — `update.*` & `hub.draining`):**
   - `UpdateServiceDiff`: valid 64-lowercase-hex `sha256` -> `Ok`; uppercase/short `sha256`, invalid `service_id`, or unknown `channel` -> `Err(CtlError::InvalidParams(_))`.
   - `UpdatePrepareResult`: `ready: false` with `busy_reason` (`1..=128` B) and `retry_after_ms` in `100..=300_000` -> `Ok`; `retry_after_ms == 99` or `300_001` -> `Err(CtlError::InvalidParams(_))`.
   - `UpdateDrainParams`: exactly one of `deadline_ms` or legacy `timeout_ms` in `500..=60_000` -> `Ok`; neither, both, `499`, or `60_001` -> `Err(CtlError::InvalidParams(_))`.
   - `UpdateApplyParams` & `UpdateApplyResult`: unique valid `components`, valid `approval_token` (`^apr_[0-9a-f]{16,64}$`), valid `plan_id` (`^upd_[0-9a-f]{16,64}$`), and valid per-service `verified_sha256` -> `Ok`; duplicates or malformed tokens -> `Err(CtlError::InvalidParams(_))`.
   - `HubDrainingParams`: `deadline_ms` in `500..=30_000` and `reconnect_after_ms` in `50..=10_000` with canonical `reason` and `handoff_mode` -> `Ok`; out-of-bounds values -> `Err(CtlError::InvalidParams(_))`.

---

### 3.2 Tier 2 — Integration Tests (Every PR, Real macOS `AF_UNIX`)

#### Mandatory macOS Socket Test Harness Rules
- **`ShortTempDir` (`< 55` bytes, `0700`, NEVER `/tmp`):**
  - Root temporary directories in `$OWO_TEST_TMPDIR` or `confstr(_CS_DARWIN_USER_TEMP_DIR)` (via `owo_ctl::darwin_user_temp_dir()`).
  - Assert directory mode `(mode & 0o022) == 0` and full socket path length `<= 103` bytes (`MAX_SUN_PATH_BYTES`).
  - Explicitly refuse `/tmp` and `/private/tmp` (`policies/security.md`).
- **`STALE_SOCKET_SPAWN_GUARD`:**
  - Wrap any `Command::spawn` inside tests that also bind/probe stale sockets with a process-global mutex (`STALE_SOCKET_SPAWN_GUARD`) to prevent macOS `FIOCLEX` FD-inheritance races where a forked child briefly inherits a listening socket FD and keeps a "dead" socket alive.

#### Required Integration Scenarios
1. **Real `owod` + 3–5 Mock Products:**
   - Start real `owod` on `ShortTempDir/owod.sock` (`0600` in `0700` dir) alongside 3–5 mock products (`mux`, `speak`, `macros`, `print`, `maker`) connecting via `connect_verified()`.
   - Verify `hello` + `register`, `health.report`, `health.get` (including synthesized `offline` for stopped services), and bidirectional `ping`/`pong`.
2. **Kernel Peer Auth & Trust Boundaries (`peer.rs`):**
   - `getpeereid()` same-UID check + mandatory `LOCAL_PEERTOKEN` (`validate_audit_token_fields` cross-checking `euid`, `egid`, `pid` against `LOCAL_PEERPID`, and rejecting all-zero + `INVALID_AUDIT_TOKEN` `[u32::MAX; 8]`).
   - Offline `Security.framework` verification (`PeerAuthPolicy { verify_code_signing: true, .. }`) without network access (`kSecCSNoNetworkAccess`).
   - Opt-in PTY-ancestry enforcement (`is_pid_descendant_of` up to `MAX_PID_ANCESTRY_HOPS = 64`): verify `PeerAuthPolicy::default().reject_pty_descendants == false` allows PTY descendants by default (tagging `CallerOrigin::PtyDescendant`), and when `deny_pty_descendants = true` (`reject_pty_descendants = true`), assert a child under a registered mock Mux PID fails closed with `ErrorCode::PtyAncestryDenied`.
   - Filesystem hardening: reject `0644` socket, `0755`/`0777` parent dir (or verify auto-tighten to `0700` for user-owned `0755` dir per `SPEC.md` §2.2), symlinked parent dir, symlinked socket (`CtlError::SymlinkRefused`), and regular file at socket path.
3. **`abilities.get` Aggregation:**
   - Verify live `AbilityManifest` aggregation across all connected mock products, single-service `service_id` filtering, and `include_offline: true` reading `0600` cached manifests (`online: false`, `pid` omitted).
4. **`command.invoke` + `mcp-policy.toml` + Opt-In Pillar 5 Micro-Approval Gate:**
   - Absent `mcp-policy.toml` or minimal `{ "schema_version": 1 }` -> all commands (including `requires_approval: true`) execute directly with zero prompts (`allow`).
   - `read_only` command under opt-in `read-only` policy -> succeeds and returns bounded `CommandInvokeResult`; non-`read_only` command -> `ErrorCode::PolicyDenied`.
   - Command under opt-in `prompt-user` policy without `approval_token` -> fails closed with `ErrorCode::ApprovalRequired`, valid `apr_<hex>` `approval_id`, and `control.approval.staged` event.
   - Replay or argument-mutated `approval_token` -> fails closed with `ErrorCode::Unauthorized`; valid single-use token -> executes once and second use fails closed with `ErrorCode::Unauthorized`.
   - Secret canary in `arguments` or product output -> fails closed with `ErrorCode::SecretRejected` without echoing the secret (`RULE-036`).
5. **Live Theme & Config Fan-Out:**
   - `theme.set` and atomic `~/.config/owo/*.toml` writes trigger `kqueue` `EVFILT_VNODE` (`2 ms` debounce) and fan out `theme.set` / `config.changed` with monotonic `generation` and `blake3` digest to all connected products with zero reload echo loops.
6. **Slow Consumer Eviction (`ErrorCode::SlowConsumer`):**
   - Attach 1 stalled subscriber (stops reading) and 2 healthy subscribers.
   - Emit `> 64` non-coalescable events (`MAX_EVENT_LANE = 64`).
   - Assert `owod` evicts **only** the stalled subscriber (best-effort `ctl.evicted` `{ reason: "slow_consumer" }` / `ErrorCode::SlowConsumer` + `shutdown(SHUT_RDWR)` + close), `SO_NOSIGPIPE = 1` prevents `SIGPIPE` crash on `owod`, and both healthy subscribers receive 100% of events without latency spikes.
7. **Pillar 1 Standalone Fallback & Non-Downgrade:**
   - Stop `owod` (or remove `owod.sock`): verify mock product keeps serving its direct `control.sock`, `owo` CLI / `owo mcp` fall back cleanly on `ENOENT`/`ECONNREFUSED`/`Unavailable`.
   - Assert security denials (`PolicyDenied`, `ApprovalRequired`, `PtyAncestryDenied`, `Unauthorized`, `SecretRejected`) NEVER trigger fallback to legacy `control.sock`.
8. **Tier 3 Sim-Transcript Drift Replay (`PROG-006`):**
   - Replay recorded Tier 3 simulation transcripts (wire frames crossing the `CtlTransport` / `PeerAuth` seam) against real `owod` over real Darwin `AF_UNIX` sockets and assert identical `Envelope` responses, `ErrorCode`s, and final registry/epoch state (`0` sim-to-real drift).
9. **Centralized Update Orchestration (`update.check`, `update.prepare`, `update.drain`, `update.apply`, `hub.draining`):**
   - **Opt-in policy gate (`prompt-user`):** When `owo_control_apply_update` (or `services.control`) is configured to `prompt-user` in `mcp-policy.toml`, `update.apply` from `AgentMcp` or `HumanUi` without `approval_token` (or from `LocalCli` without `confirmed: true`) fails closed with `ErrorCode::ApprovalRequired` and stages a Micro-Approval Card; replaying a consumed `approval_token` fails with `ErrorCode::Unauthorized`. Under default `allow`, `update.apply` executes directly.
   - **Busy-product refusal (`update.prepare` `ready: false`):** Mock `print` replies `{ ready: false, busy_reason: "active_print_job", retry_after_ms: 5000 }`; assert `owod` skips draining/swapping `print` (`outcome: "refused_busy"`), leaves the mock `print` process untouched, and only proceeds when `force: true` is explicitly confirmed.
   - **Drain timeout (`update.drain` `deadline_ms`):** Mock product accepts `update.prepare` (`ready: true`) but stalls on `update.drain` past `deadline_ms` (`500 ms`); assert `owod` aborts the swap (`outcome: "failed"`, `reason: "drain_timeout"`) and preserves the original binary untouched on disk.
   - **Failed-health rollback:** Swap a mock product binary with a deliberately broken target (exits non-zero or reconnects reporting `status: "error"` / wrong version); assert `owod` detects health verification failure/timeout, atomically restores the previous backup, relaunches it until `healthy`, and reports `outcome: "rolled_back"` (`rolled_back: true`).
   - **`owod` self-update-last `hub.draining` handoff:** Run `update.apply` across `["speak", "mux", "owod"]`; assert deterministic execution order (`speak` -> `mux` -> `owod` last), broadcast of `hub.draining` (`reason: "self_update"`, `handoff_mode: "launchd_fd"`), zero unlink of inherited sockets, and clean re-registration of all products after handoff.

---

### 3.3 Tier 3 — Deterministic Seeded Chaos Simulation (Saved Seeds Every PR; 1,000-Seed Soak Nightly / Pre-Release)

All Tier 3 scenarios run in-process over `InMemoryTransport`, `InMemoryListener`, `SimClock`, `SimPeerAuth`, and a deterministic `u64`-seeded PRNG. Every run logs `seed=<u64>` and replays identically from `(seed, git_commit)`.

#### Required Chaos Scenarios
1. **`owod` Restart Storms:** Kill and rebind the simulated hub `5x` mid-RPC and mid-fan-out; verify stale registrations are cleared, clients reconnect via `ReconnectMachine` + `DirWatcher`, zero leaked sessions/pending IDs, and exact 1:1 re-registration once calm.
2. **Half-Open Sockets:** Freeze a peer (stops reading and writing without sending EOF/FIN); advance `SimClock` past `WRITE_TIMEOUT_MS` (`2_000 ms`) and `LIVENESS_TIMEOUT_MS` (`45_000 ms`, 3 missed pongs) -> assert `owod` reaps the peer, frees its connection slot, and updates `HealthTable`.
3. **Concurrent Fan-Out Races:** Interleave `theme.set` and `config.changed` updates with `event.subscribe`, `event.unsubscribe`, and abrupt disconnects across `10` products -> assert monotonic `generation` delivery, latest-wins coalescing for `theme.set`/`config.changed`, and zero deadlocks or `CtlError::LockPoisoned`.
4. **20-Client Thundering Herd Reconnect:** Drop `owod` with `20` connected products -> restart -> assert seeded jitter spreads reconnect timestamps across `[188 ms, 312 ms]` initial window, `MAX_CONNECTIONS` (`64`) cap holds, and `RESERVED_HEALTH_SLOTS` (`4`) continue answering `health.get` during peak storm.
5. **Graceful Drain During In-Flight RPCs:** Trigger `update.drain` (`deadline_ms: 2_000`) / `SIGTERM` while `10` `command.invoke` RPCs are in flight -> assert `owod` emits `hub.draining` (and `ctl.evicted` `{ reason: "hub_draining" }`), rejects new non-health RPCs with `ErrorCode::Unavailable` (`retryable: true`), completes or deterministically fails every in-flight RPC within `deadline_ms`, and exits cleanly without unlinking `launchd`-owned sockets.
6. **Centralized Update Chaos (Busy Refusal, Drain Timeout, Failed-Health Rollback & Self-Update-Last Handoff):**
   - Inject randomized `update.prepare` refusals (`ready: false`, `busy_reason: "active_dictation"` / `"active_print_job"`, `retry_after_ms`) and assert busy products are never drained unless `force: true`.
   - Advance `SimClock` past `update.drain` `deadline_ms` on stalled peers -> assert swap is aborted with zero partial disk mutation.
   - Inject post-swap health verification failures (`status: "error"`, wrong version, or reconnect timeout under `SimClock`) -> assert automatic rollback restores the previous version and re-establishes `healthy` status.
   - Verify across all seeds that `update.apply` executes leaf products first (`speak`, `macros`, `print`, `maker`, `harness`), then `mux`, and `owod` **last** via `hub.draining` + `launchd_fd` handoff with zero dropped registrations once calm.

#### Mandatory Calm Phase & Post-Calm Invariants
After every fault-injection sequence, disable faults, advance `SimClock` through a calm window, and assert **all 6 invariants**:
1. `Registry` entries match live connected peers 1:1 (zero ghost or duplicate `service_id`s).
2. `pending_inflight_requests == 0` in both directions when idle.
3. Every live subscriber's `theme_preset` and `config_rev` equals `owod`'s authoritative `ConfigGeneration`.
4. `active_connections == 0` after all clients disconnect (and `IDLE_IDENT` timer arms cleanly).
5. `health.get` returns `status == "healthy"` with `0` poisoned locks.
6. Re-running with the same `seed` produces the exact same event/error transcript hash.

#### Release-Build Zero-Sim-Symbol CI Gate (`PROG-045`)
Every CI run building release artifacts (`crates/owo-ctl` and `owod`) MUST assert that **zero** `owo_ctl::sim` symbols exist in release outputs:

```bash
# Example CI gate (run after `cargo build --release --locked` with default features)
RLIB="target/release/libowo_ctl.rlib"
test -f "$RLIB" || { printf 'ERROR: missing release artifact: %s\n' "$RLIB" >&2; exit 1; }
ALL_SYMS="$(nm -g "$RLIB")"
SIM_SYMS="$(printf '%s\n' "$ALL_SYMS" | grep -E 'owo_ctl[0-9a-z_]*sim|InMemoryTransport|InMemoryListener|SimClock|SimPeerAuth' || true)"
if [ -n "$SIM_SYMS" ]; then
  printf 'ERROR: sim symbols leaked into release build:\n%s\n' "$SIM_SYMS" >&2
  exit 1
fi
```

---

### 3.4 Tier 4 — Agent Fuzzing (Pre-Release & Daily via `agent-fuzzing` Skill)

#### Machine-Readable Agent Entry Points (`PROG-010`, `PROG-012`, `PROG-013`)
- **Production read-only doors:** `owo daemon status --json`, `owo abilities --json`, `owo health --json` (backed by an atomically written `0600` external heartbeat file so health probes never hang even if `owod` is wedged, plus `RESERVED_HEALTH_SLOTS = 4` on `owod.sock`).
- **Sim-build-only door (`#[cfg(feature = "sim")]`):** `owod-sim --seed <u64> --scenario <name> --json` for Rung 1 automated agent fuzzing.

#### Adversarial UDS Fuzzing Vectors
1. **Garbage & Malformed Wire:** Random byte streams, invalid UTF-8, NUL bytes mid-JSON, trailing CR/LF, `> 64`-deep nested JSON arrays/objects, duplicate/negative/zero `req.id`.
2. **Pre-Allocation OOM Probes:** Send `0xFFFF_FFFF`, `0x8000_0000`, or `MAX_FRAME_BYTES + 1` (`0x0004_0001`) as the 4-byte length prefix followed by `0..16` bytes and stall -> assert immediate `ErrorCode::FrameTooLarge` + close with zero heap spike.
3. **Partial Slowloris Frames:** Send 1 byte every `500 ms` without completing frame #1 (`hello`) -> assert `owod` closes the connection at `HANDSHAKE_TIMEOUT_MS` (`2_000 ms`) and frees the slot.
4. **`service_id` Spoofing & Hijacking:** Register an already-active `service_id` (e.g. `"mux"` or `"speak"`) from a second client or forge `client.pid` != kernel `LOCAL_PEERTOKEN` PID -> assert `owod` binds identity strictly to kernel `(pid, pidversion, audit_token)` + `Security.framework` Team ID and rejects hijacking (`ErrorCode::Conflict` / `ErrorCode::Unauthorized`).
5. **Event & RPC Flooding:** Blast `> 60 req/s` (burst `> 120`), `> 5 approval cards/min` (`64` global pending cap), or saturate all `MAX_CONNECTIONS` (`64`) slots -> assert `ErrorCode::RateLimited` / `ErrorCode::Unavailable`, bounded memory, and `RESERVED_HEALTH_SLOTS` (`4`) still answering `< 2 s`.
6. **Symlink & Permission Races on Socket Dir / File:** Mutate socket dir to `0755`/`0777`, socket to `0644`, swap dir or socket with a symlink during `bind`/`connect` TOCTOU window, pass `..` traversal or `104`-byte path -> assert fail-closed `SymlinkRefused` / `InsecurePermissions` / `InvalidPath`.
7. **`RULE-036` Secret Leak Oracle:** Inject synthetic canary strings matching secret patterns (API keys, private key headers, `approval_token`s) into frames and env -> assert `ErrorCode::SecretRejected` and `0` plaintext canary occurrences across logs, `audit.jsonl`, Control Console ring buffer, and `--json` outputs.

#### Finding Bar & Regression Shrink Workflow
Any confirmed panic, hang, OOM, auth/policy bypass, secret leak, nondeterministic seed, or broken post-calm invariant MUST be minimized to the smallest failing input/seed and committed as a permanent regression test in the **lowest reproducing tier** (Tier 1 for framing/codec, Tier 2 for kernel/UDS, Tier 3 for chaos/concurrency).
