# `owo-ctl/v1` Incremental Migration & Backwards Compatibility Plan

**Status:** Normative (v1)  
**Wire Protocol:** [`SPEC.md`](SPEC.md) (`u32 BE` length-prefixed UTF-8 JSON over `0600` `AF_UNIX`)  
**Hub Daemon:** [`OWOD.md`](OWOD.md) (optional `launchd` socket-activated `owod`, `dev.constdecimalserrno.owod`)  
**Verification Matrix:** [`VERIFICATION.md`](VERIFICATION.md) (`RULE-030` 4-tier verification & chaos/fuzzing)  
**Shared Crate:** [`crates/owo-ctl`](../../../crates/owo-ctl/src/lib.rs) (`MIT OR Apache-2.0`, zero async runtime)  
**Charter Alignment:** [`CHARTER.md`](../../../CHARTER.md) Pillars 1, 2, 3, 5, and 6

---

## 1. Migration Objectives & Global Compatibility Invariants

Migrating **The OwO Line** (`owo-control`, `owo-mux`, `owo-speak`, `owo-macros`, `owo-print`, `owo-maker`, `owo-hardware`, `owo-harness`, `owo-pixel`, `owo-engine`, `owo-room`) from three incompatible legacy IPC dialects onto unified `owo-ctl/v2.0.0` + optional `owod` MUST uphold five non-negotiable invariants across every wave:

1. **Zero Standalone Breakage (Pillar 1):** `owod` is strictly optional. Every product MUST boot, watch `~/.config/owo/*.toml` via local `kqueue`, serve its direct `0600` `control.sock`, and verify on-disk `~/Library/Application Support/owo/approvals/apr_*.json` when `owod.sock` is absent, stopped, or unreachable. Every product CI suite MUST stay green with `owod` absent.
2. **Zero Offline / `--locked` Build Breakage:** Every Rust repo enforces `unknown-git = "deny"` in `deny.toml` and builds offline with `cargo test --locked`. `crates/owo-ctl` is distributed via `scripts/sync-spec.sh` into `<repo>/.owo-spec/crates/owo-ctl/` (excluding `target/` and `Cargo.lock`) with dependencies restricted strictly to `libc`, `serde`, and `serde_json` (already in every OwO `Cargo.lock`). Downstream Rust repos consume `owo-ctl = { path = ".owo-spec/crates/owo-ctl" }` and MUST keep `.owo-spec/crates/owo-ctl` **outside** `[workspace.members]`.
3. **Zero Existing Test Regression:** All existing product IPC, MCP, UI, and bridge test suites remain green throughout Waves 1–4. Legacy `control.sock` wire dialects are NOT mutated in place during dual-stack rollout; products speak `owo-ctl/v1` outbound to `owod.sock` while keeping inbound `control.sock` intact.
4. **Fail-Closed Security & Wire Cross-Talk Immunity (Pillar 2):**
   - `owod.sock` uses `u32 BE` length-prefixed framing (`1..=262_144` B). Any accidental legacy NDJSON write begins with `{` (`0x7B`), which decodes as `>= 0x7B000000` (`> 2 GiB >> 262_144` B) and is rejected before allocation with `ErrorCode::FrameTooLarge`.
   - Security errors (`UNAUTHORIZED`, `PTY_ANCESTRY_DENIED`, `POLICY_DENIED`, `APPROVAL_REQUIRED`, `SECRET_REJECTED`, `CtlError::PeerUidMismatch`, `CtlError::SymlinkRefused`, `CtlError::InsecurePermissions`) MUST fail closed immediately and MUST NEVER fall back to legacy sockets.
   - Only `ENOENT`, `ECONNREFUSED`, or `ErrorCode::Unavailable` (hub draining) trigger dual-stack fallback to legacy per-service `control.sock`.
5. **No Data-Plane Leakage (`RULE-036`):** Raw PTY streams, Speak audio PCM / decrypted transcripts / `.owoe` vaults, Print camera JPEGs / G-code, Maker CAD blobs, and secrets MUST NEVER traverse `owod.sock` ([`SPEC.md` §7](SPEC.md#7-control-plane-vs-data-plane-boundary-normative)).

---

## 2. Legacy IPC Dialects Baseline

| Product | Language | Legacy Socket Path | Legacy Wire Dialect | Current Peer Auth | Migration Strategy |
|---|---|---|---|---|---|
| `owo-mux` | Rust | `~/Library/Application Support/owo/mux/control.sock` (1-release compat `owo-mux/control.sock`) | Custom JSON-RPC 2.0 (`ping` -> `{}`, `health`, `tools/list`, `tools/call` raw JSON, `ctl/call`, `ctl/watch_stage`; no `service/describe`) | `getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` Team ID + `LOCAL_PEERPID` PTY ancestry | Wave 3: outbound `owo-ctl/v1` to `owod.sock` + full `AbilityManifest`; retain inbound `control.sock` for standalone |
| `owo-speak` | Rust (child helper pipe) | `~/Library/Application Support/owo/speak/control.sock` (served by `owo-speak control-socket serve`) | Non-JSON-RPC `{"op": ...}` (`CONTROL_PROTOCOL_VERSION = 2`) + `watch_events` NDJSON | `getpeereid` + fail-closed `LOCAL_PEERTOKEN` (`libbsm`) | Wave 3: outbound `owo-ctl/v1` inside helper process (preserving `owo-ui` zero-net audit); retain inbound `op` socket |
| `owo-macros` | Swift (`swiftc`, no Cargo) | `~/Library/Application Support/owo/macros/control.sock` | Service RPC v1 JSON-RPC 2.0 (`ping`, `health`, `service/describe`, `tools/call`) | `getpeereid` + `LOCAL_PEERTOKEN` UID + `LOCAL_PEERPID` | Wave 4: `< 100`-line `Darwin` + `Foundation` Swift `owo-ctl/v1` client verified against golden fixtures; retain `control.sock` |
| `owo-print` | Rust (vendored `owo-ipc`) | `~/Library/Application Support/owo/print/control.sock` | Service RPC v1 JSON-RPC 2.0 (`360 s` slicing timeout) + `mux_bridge.rs` client | `getpeereid` fail-closed; **`LOCAL_PEERTOKEN` best-effort (`Option`)** | Wave 4: replace vendored `ipc/` with `.owo-spec/crates/owo-ctl` (closes Gap #1); outbound `owod.sock` + non-blocking job dispatch |
| `owo-maker` | Rust (vendored `owo-maker-ipc`) | `~/Library/Application Support/owo/maker/control.sock` | Service RPC v1 JSON-RPC 2.0 | `getpeereid` + fail-closed `LOCAL_PEERTOKEN` | Wave 4: replace duplicated framing/peer/transport in `owo-maker-ipc` with `.owo-spec/crates/owo-ctl`; outbound `owod.sock` |
| `owo-harness` | Rust (macOS + Linux CI) | Client only (`tools/mcp/src/ipc.rs`, `tools/control-panel/src/main.rs`) | Vendored Service RPC v1 + legacy `owo-mux/control.sock` probe | `getpeereid` / `LOCAL_PEERTOKEN` (macOS) + `SO_PEERCRED` (Linux) | Wave 4: replace `tools/mcp/src/ipc.rs` with `.owo-spec/crates/owo-ctl`; update control-panel socket resolution; exclude `.owo-spec/` in `check-pins-and-lockfiles.py` |
| `owo-pixel` | Rust (`libexec/owo-pixeld`) | `~/Library/Application Support/owo/pixel/control.sock` | Native `owo-ctl/v2.0.0` (`u32 BE` framing + SemVer `hello`) | `getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` | Born on `owo-ctl/v2.0.0`: outbound `owod.sock` + unified `control.sock`; emits `LOCKED_BY_HUMAN` on Instant Human Takeover Lock and `ArtifactRef` for sprite exports |
| `owo-engine` | Rust (`libexec/owo-engined`) | `~/Library/Application Support/owo/engine/control.sock` | Native `owo-ctl/v2.0.0` (`u32 BE` framing + SemVer `hello`) | `getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` | Born on `owo-ctl/v2.0.0`: outbound `owod.sock` + unified `control.sock`; uses `job.*` + `ArtifactRef` for `.lpak`/WASM builds |
| `owo-room` | Rust (`libexec/owo-roomd`) | `~/Library/Application Support/owo/room/control.sock` | Native `owo-ctl/v2.0.0` (`u32 BE` framing + SemVer `hello`) | `getpeereid` + `LOCAL_PEERTOKEN` + `Security.framework` | Born on `owo-ctl/v2.0.0`: outbound `owod.sock` + unified `control.sock`; metadata-only control plane (P2P media stays off `owod.sock`) |

### 2.1 Unifying Standalone `control.sock` onto `owo-ctl/v2.0.0` (G7)

To eliminate the three incompatible legacy dialects on standalone `control.sock` sockets:
- **New products (`owo-pixel`, `owo-engine`, `owo-room`)** MUST speak `owo-ctl/v2.0.0` (`u32 BE` framing + SemVer `hello` handshake) on **both** outbound `owod.sock` and inbound standalone `control.sock` from day one.
- **Existing products (`owo-mux`, `owo-speak`, `owo-macros`, `owo-print`, `owo-maker`)** keep their legacy inbound `control.sock` dialect during Waves 2–4 dual-stack rollout, then migrate their standalone `control.sock` listener onto `owo-ctl/v2.0.0` framing + SemVer `hello` (auto-distinguishable from legacy NDJSON because `{` = `0x7B` decodes to `> 2 GiB` under `u32 BE`), so Pillar 1 standalone fallback and `owod.sock` speak one wire protocol (including `state.watch` and `job.status` in standalone mode).

---

## 3. Existing Hardening Gaps Tracked & Closed

All three product-level hardening gaps identified in the 10-agent IPC audit (plus three transport-level `owo-ipc` gaps already fixed in Wave 1b `crates/owo-ctl`) are explicitly tracked here and MUST be verified closed before Wave 4b deprecation:

| ID | Gap Identified in Audit | Where It Lives | Wave | Closure Mechanism & Verification |
|---|---|---|---|---|
| **GAP-1** | **`owo-print` best-effort `LOCAL_PEERTOKEN`:** `LOCAL_PEERTOKEN` and `LOCAL_PEERPID` are stored as `Option` and silently skipped on failure instead of failing closed. | `owo-print/crates/owo-print-cli/src/ipc/peer.rs` | **Wave 4** | Delete vendored `src/ipc/` transport/peer code and adopt `.owo-spec/crates/owo-ctl` (`verify_peer_with_policy` + `validate_audit_token_fields` rejecting all-zero and `INVALID_AUDIT_TOKEN` `[u32::MAX; 8]`). Verified by Tier 2 `LOCAL_PEERTOKEN` cross-check test. |
| **GAP-2** | **Legacy `owo-mux/control.sock` path drift:** Hardcoded `~/Library/Application Support/owo-mux/control.sock` diverges from canonical `~/Library/Application Support/owo/mux/control.sock`. | `owo-control/crates/owo-cli/src/ui_api.rs`, `owo-harness/tools/control-panel/src/main.rs` | **Wave 2 & Wave 4** (retired Wave 4b) | Resolve in strict order: (1) `owod.sock` (`SPEC.md` §2.1), (2) canonical `~/Library/Application Support/owo/mux/control.sock`, (3) 1-release fallback `owo-mux/control.sock`. Remove fallback (3) at Wave 4b deprecation gate. |
| **GAP-3** | **`owo-control` subprocess `owo-mux ctl ui open` & cold `owo ui serve-socket`:** Spawning cold subprocesses with `15–40 ms` polling loops instead of persistent IPC, and `peer.pid == parent_id()` auth breaking under PID 1 `launchd`. | `owo-control/crates/owo-cli/src/ui_api.rs`, `owo-mux/crates/owo-mux-core/src/owo_ui.rs` | **Wave 2 & Wave 3** | `owo ui <surface>` routes via `owod.sock` `command.invoke` (`mux.open_ui_surface`); `OwO Mux` `WKURLSchemeHandler` attaches directly to warm `launchd`-managed `ui.sock` authenticated against `registered_mux_pid` + `LOCAL_PEERTOKEN` + `Security.framework` + `is_pid_descendant_of()` (`OWOD.md` §4.2). |
| **GAP-T1..T3** *(already closed in Wave 1b)* | Legacy `owo-ipc` gaps: (T1) `create_dir_all` + `set_permissions(0o700)` umask race; (T2) stale-socket TOCTOU race between `connect()` and `remove_file()`/`bind()`; (T3) unverified `LOCAL_PEERTOKEN` `euid`/`egid`/`pid`/`INVALID_AUDIT_TOKEN`. | `owo-control/crates/owo-ipc/src/{transport,peer}.rs` | **Wave 1b** (landed in `crates/owo-ctl`) | Closed in `crates/owo-ctl/src/{transport,peer}.rs` via `UMASK_LOCK` + `umask(0o077)` + `O_DIRECTORY \| O_NOFOLLOW` + `fchmod(0o700)`, `.owod.lock` `flock(LOCK_EX \| LOCK_NB)`, and `validate_audit_token_fields()`. Adopted across all Rust repos in Waves 2–4. |

---

## 4. 4-Wave Dual-Stack Rollout Plan

### Wave 1 — `owo-spec` (Foundation — Landed)

- **Scope:**
  - Normative protocol & daemon specs: `protocols/owo-ctl/v1/{SPEC,OWOD,MIGRATION,VERIFICATION}.md`.
  - 10 Draft 2020-12 schemas (`protocols/owo-ctl/v1/schemas/*.schema.json`) and golden conformance vectors (`fixtures/valid-frames.json`, `fixtures/invalid-frames.json`).
  - Handrolled zero-async Rust crate `crates/owo-ctl/` (`edition = "2024"`, `MIT OR Apache-2.0`, deps `libc`, `serde`, `serde_json` only; compile-time `#[cfg(any(test, feature = "sim"))]` seams).
  - Sync pipeline: `scripts/sync-spec.sh` and `.github/workflows/propagate-spec.yml` mirror `protocols/owo-ctl/v1/` and `crates/owo-ctl/{Cargo.toml,src/}` into `<repo>/.owo-spec/` with exact `SPEC_VERSION` lockstep.
- **Checklist (`OwO-Workshop/owo-spec`):**
  - [x] `SPEC.md`, 10 Draft 2020-12 schemas, golden valid/invalid fixtures, `scripts/validate-owo-ctl.py` (#40 / PR #45).
  - [x] `crates/owo-ctl/` + `scripts/sync-spec.sh` + CI `verify-rust` (macOS + Ubuntu, `--locked`, banned-crate check) (#41 / PR #46).
  - [x] `OWOD.md` + `products/owo-control.md` update (#42 / PR #47).
  - [x] `MIGRATION.md` + `VERIFICATION.md` + `.github/workflows/ci.yml` required-files gate (#43).
- **Compatibility Invariant:** Strictly additive in `owo-spec`; downstream repos only ingest changes via reviewed `propagate-spec.yml` sync PRs.
- **Rollback:** Revert the sync PR in any downstream repo; `SPEC_VERSION` pins each repo atomically.

---

### Wave 2 — `owo-control` (Optional `owod` Hub Daemon & Thin Dual-Stack Facades)

- **Scope (`OwO-Workshop/owo-control` + `OwO-Workshop/homebrew-owo`):**
  - Consume `owo-ctl = { path = ".owo-spec/crates/owo-ctl" }` (outside `[workspace.members]`).
  - Add `crates/owod` implementing [`OWOD.md`](OWOD.md):
    - `launchd` LaunchAgent template `launchd/dev.constdecimalserrno.owod.plist` (`SockPathMode = 384`, `KeepAlive = false`, `RunAtLoad = false`, `OwoCtlSocket` + `OwoUiSocket`).
    - Pure `kqueue` reactor (`0%` idle CPU, `0 MB` idle RAM, `< 5 ms` wake, `120 s` idle exit without unlinking `launchd`-owned sockets).
    - Six in-memory tables (`Registry`, `HealthTable`, `ConfigGeneration`, `UpdateInventory`, `EventBus`, `StateTable`), `abilities.get` aggregation (live + `0600` offline cache), and single-point `command.invoke` pipeline (`mcp-policy.toml` + `CallerOrigin` PTY-ancestry + Pillar 5 Micro-Approval Cards).
    - Graceful drain (`update.drain` / `SIGTERM`, `ctl.evicted` `"hub_draining"`, `ExitTimeOut = 5 s`).
  - Dual-stack routing in `crates/owo-cli`:
    - `discovery.rs`: probe `owod.sock` first (`250 ms` timeout); merge live `owod` registrations with LaunchServices `OwOComponent` + legacy per-service `control.sock` / `broker.sock` (fixing **GAP-2** fallback order: `owod.sock` -> `owo/mux/control.sock` -> 1-release compat `owo-mux/control.sock`).
    - `mcp.rs`: thin stdio facade driving `tools/list` from `owod` `abilities.get` + `notifications/tools/list_changed`, routing `tools/call` to `command.invoke`, and falling back to legacy `control.sock` ONLY on `ENOENT` / `ECONNREFUSED` / `Unavailable`. Update `EMBEDDED_SPEC_DOCS` allowlist for new `.owo-spec/protocols/owo-ctl/v1/` docs.
    - `ui_api.rs` / `ui_http.rs`: serve warm `ui.sock` inside `owod`, push `mux.open_ui_surface` over `owod.sock` (closing **GAP-3**), fan out `theme.set` / `config.changed` through `owod`, add the Control Console / Mini-Terminal panel (`OWOD.md` §4.2), and retain `propagate_theme_to_mux` / `propagate_theme_to_speak` + in-process `UiLoopbackServer` fallback when `owod` is absent or a product has not yet migrated.
    - CLI commands: `owo <service> <action> [--flag val]` + generated `owo <service> --help` ([`products/owo-control.md` §3b](../../../products/owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)), `owo abilities`, `owo health`, `owo run <service>.<command>`, `owo daemon {install,uninstall,status,restart,drain}` + `hello.daemon_version` mismatch auto-drain.
  - Ship `Formula/owo.rb` in `OwO-Workshop/homebrew-owo` installing **`bin/owo`** on `$PATH` only, with `owod`, `owo-fetch`, and `owo-hw-broker` placed off `$PATH` in **`libexec/`**.
- **Per-Product Checklist (`owo-control`):**
  - [ ] Sync `.owo-spec/` and add `owo-ctl = { path = ".owo-spec/crates/owo-ctl" }` with `cargo test --workspace --locked` passing offline.
  - [ ] Implement `crates/owod` (`kqueue`, `launch_activate_socket`, 6 tables, `command.invoke`, Control Console ring buffer).
  - [ ] Wire dual-stack `owo mcp`, `owo ui`, `owo abilities`, `owo health`, `owo run`, `owo daemon`.
  - [ ] Close **GAP-2** (`ui_api.rs` path resolution order) and **GAP-3** (`mux.open_ui_surface` + warm `ui.sock`).
  - [ ] Verify `scripts/ci.sh` zero-banned-crate gate and zero-sim-symbol release gate (`VERIFICATION.md` §3.3).
  - [ ] Run full existing integration suite (`cli_mcp_tests`, `ui_server_tests`, `ui_speak_tests`, `ui_print_tests`) both **with `owod` running** and **with `owod` stopped**.
- **Compatibility Invariant:** Every `owo` CLI, `owo mcp`, and `owo ui` invocation produces identical user-visible behavior when `owod` is not installed or stopped.
- **Rollback / Fallback:** Run `owo daemon uninstall` (or `launchctl bootout gui/$(id -u) dev.constdecimalserrno.owod`); `owo` CLI, `owo mcp`, and `owo ui` immediately fall back to legacy per-service sockets with zero user intervention.

---

### Wave 3 — `owo-mux` + `owo-speak` (Flagship Dual-Stack Proof)

Both flagship apps migrate in parallel against `owod`, proving live `theme.set` / `config.changed` fan-out, live `AbilityManifest` registration, and `Speak -> Mux` non-PII event delivery.

#### 3A. `OwO-Workshop/owo-mux`
- **Changes:**
  - Add `owo-ctl = { path = ".owo-spec/crates/owo-ctl" }` (outside `[workspace.members]`).
  - Spawn a background `QOS_CLASS_UTILITY` `owo-ctl` client thread using `ReconnectMachine` (`250 ms`..`10 s` seeded backoff) + `DirWatcher` (`EVFILT_VNODE`, `0%` idle CPU when `owod.sock` absent).
  - Register `service_id: "mux"` with full `AbilityManifest` (fixing today's `service/describe` gap): `mux.open_session`, `mux.open_ui_surface`, `mux.version`, `mux.health`, plus existing `owo_mux_*` commands, `mux.session.attention` event, and surfaces.
  - Handle inbound `owod` `theme.set` / `config.changed` notifications (comparing `(file, blake3)` to suppress echo reloads) and `command.invoke` requests (including `mux.open_ui_surface`, closing **GAP-3**).
  - Subscribe to `speak.*` lifecycle metadata events via `owod` (`event.subscribe`), falling back to direct `bridges.rs` `speak/control.sock` polling when `owod` is absent.
  - Attach `WKURLSchemeHandler` (`owo-ui://`) to warm `ui.sock` when available, falling back to `owo ui serve-socket` when `owod` is absent (**GAP-3**).
  - Preserve `owo/mux/control.sock` (and 1-release compat `owo-mux/control.sock`), `LOCAL_PEERPID` PTY-ancestry isolation, and 4-slot health overflow pool.
- **Checklist (`owo-mux`):**
  - [ ] Sync `.owo-spec/` and wire `owo-ctl` path dep (`cargo test --workspace --locked` green offline).
  - [ ] Background `QOS_CLASS_UTILITY` `owod.sock` client with `DirWatcher` + `ReconnectMachine` + `SecurityHalted` on auth/perm errors.
  - [ ] Register full `AbilityManifest` (`open_session`, `open_ui_surface`, `version`, `health`, surfaces, events).
  - [ ] Handle live `theme.set`, `config.changed`, `update.drain`, `health.report`, and `speak.*` subscription.
  - [ ] Warm `ui.sock` attachment with cold fallback; verify `tests/control.rs` + `tests/bridges.rs` pass with `owod` both running and stopped.
- **Compatibility Invariant:** Standalone `OwO Mux` boots and passes all 8,000+ lines of `control.rs` / `bridges.rs` tests with `owod` absent; PTY descendants are tagged `CallerOrigin::PtyDescendant` and fail closed (`PTY_ANCESTRY_DENIED`) when `deny_pty_descendants = true` is opted into in `mcp-policy.toml` whether calling `control.sock` directly or via `owod`.
- **Rollback / Fallback:** Disable outbound `owod` dial (or stop `owod`); Mux falls back to local `kqueue` config watching, direct `control.sock`, and `bridges.rs` Speak polling.

#### 3B. `OwO-Workshop/owo-speak`
- **Changes:**
  - **Zero-net boundary preservation:** `owo-ui` MUST keep zero `_socket` / `_connect` symbols (`audit-zero-net.sh`). The `owo-ctl/v1` client MUST live exclusively inside the isolated sibling helper process (`owo-speak control-socket serve`), relaying `theme.set` / `config.changed` / `command.invoke` over the existing stdin/stdout JSONL `ControlPipeMessage` pipe.
  - Add `owo-ctl = { path = ".owo-spec/crates/owo-ctl" }` to the helper crate (outside `[workspace.members]`).
  - Register `service_id: "speak"` with `AbilityManifest`: `speak.start_dictation`, `speak.stop_dictation`, `speak.version`, `speak.health`, `speak.status`, and non-PII `speak.*` events (`speak.dictation.state`, `speak.meeting.state`).
  - **Strict Pillar 2 boundary:** `event.emit` payloads MUST stay `<= 4_096` B and carry status/seq/opaque `record_id` metadata ONLY — zero raw audio PCM, zero decrypted transcripts, zero `.owoe` vault keys.
  - Keep existing `CONTROL_PROTOCOL_VERSION = 2` (`{"op": ...}`) on `~/Library/Application Support/owo/speak/control.sock` untouched during Waves 3–4.
- **Checklist (`owo-speak`):**
  - [ ] Sync `.owo-spec/` and add `owo-ctl` path dep to the helper crate (`cargo test --workspace --locked` green offline).
  - [ ] Verify `audit-zero-net.sh` passes with zero `_socket`/`_connect` symbols in `owo-ui`.
  - [ ] Implement outbound `owod.sock` connector inside `owo-speak control-socket serve` relaying over `ControlPipeMessage`.
  - [ ] Register `AbilityManifest` (`start_dictation`, `version`, `health`), publish `health.report` + metadata-only `speak.*` events, apply live `theme.set` / `config.changed`.
  - [ ] Verify `control_socket_tests` and `ui_speak_tests` pass with `owod` running and stopped.
- **Compatibility Invariant:** Legacy `{"op": ...}` `control.sock` and `watch_events` remain 100% compatible for older Mux/Control builds; `owo-ui` remains zero-network.
- **Rollback / Fallback:** Stop `owod` or revert helper connector; `owo-speak` continues serving `speak/control.sock` and local `kqueue` config reload unchanged.

---

### Wave 4 — `owo-macros`, `owo-print`, `owo-maker`, `owo-harness` + Deprecation Gate

#### 4A. `OwO-Workshop/owo-macros` (Swift, No Cargo)
- **Changes:**
  - Implement a `< 100`-line `Darwin` + `Foundation` Swift `owo-ctl/v1` framing & client module (`src/ctl_client.swift`, modeled on [`SPEC.md` §10](SPEC.md#10-minimal-stdlib-only-framing-reference--100-lines)) compiled directly via `swiftc` in `install.sh` (zero SwiftPM, zero Rust FFI).
  - Enforce `u32 BE` length bounds (`1..=262_144` B before allocation), iterative JSON nesting depth `<= 64`, `SUN_LEN <= 103` with `_CS_DARWIN_USER_TEMP_DIR` fallback, `getpeereid()` + `LOCAL_PEERTOKEN` cross-check, and `SO_NOSIGPIPE = 1`.
  - Verify the Swift codec directly against `.owo-spec/protocols/owo-ctl/v1/fixtures/valid-frames.json` and `invalid-frames.json` in `tests/tests.swift`.
  - Connect optionally to `owod.sock` on a background `DispatchQueue.utility` queue to register `service_id: "macros"` (`AbilityManifest` for all 11 `owo_macros_*` tools, `macros.version`, `macros.health`), handle `theme.set` / `config.changed`, and publish `macros.trigger` metadata events while keeping `macros/control.sock` for standalone mode.
- **Checklist (`owo-macros`):**
  - [ ] Sync `.owo-spec/` (bringing in `protocols/owo-ctl/v1/fixtures/*.json`).
  - [ ] Implement `< 100`-line `Darwin` + `Foundation` framing/client in `src/ctl_client.swift` and wire into `install.sh` `swiftc` invocation.
  - [ ] Add golden fixture conformance test in `tests/tests.swift` covering all `valid-frames.json` and `invalid-frames.json` vectors.
  - [ ] Verify standalone `macros/control.sock` and Concept C `apr_*` Micro-Approval Cards pass with `owod` absent.
- **Compatibility Invariant:** Pure `swiftc` build with zero external dependencies; `macros/control.sock` Service RPC v1 unchanged in standalone mode.
- **Rollback / Fallback:** Stop `owod` or skip `ctl_client.swift` startup; `owo-macros` serves `macros/control.sock` directly.

#### 4B. `OwO-Workshop/owo-print`
- **Changes:**
  - Replace vendored `crates/owo-print-cli/src/ipc/` with `.owo-spec/crates/owo-ctl` — **closing GAP-1** (`LOCAL_PEERTOKEN` upgraded from best-effort `Option` to fail-closed `verify_peer_with_policy` + `validate_audit_token_fields`).
  - Have `owo-printd` connect outbound to `owod.sock` (`service_id: "print"`), register `AbilityManifest` (`print.status`, `print.version`, `print.health`, fleet commands), publish `print.job.state` metadata events (`<= 4 KiB`; zero camera JPEGs or G-code), and update `update.readiness` (`"busy"` with `busy_reason: "printing plate #N"` during active prints).
  - **No head-of-line blocking:** Slicing / long-running jobs (legacy `360 s` timeout) MUST dispatch off the `owod.sock` reader/writer loop, returning a `job_id` immediately and streaming status via `event.emit` so heartbeats (`15 s`) and `theme.set` fan-out never stall.
  - Retain `print/control.sock`, `services/print.json`, and `mux_bridge.rs` / `terminal_bridge.rs` fallback when `owod` is absent.
- **Checklist (`owo-print`):**
  - [ ] Sync `.owo-spec/` and replace `crates/owo-print-cli/src/ipc/` with `.owo-spec/crates/owo-ctl` (offline `--locked` green).
  - [ ] Verify **GAP-1 closed**: `LOCAL_PEERTOKEN` fail-closed test rejecting `INVALID_AUDIT_TOKEN` (`[u32::MAX; 8]`).
  - [ ] Outbound `owod.sock` registration, `update.readiness` busy reporting, non-blocking long-job dispatch, and `print.job.state` events.
  - [ ] Verify standalone `owo-print` CLI + `print/control.sock` + `mux_bridge.rs` pass with `owod` absent.
- **Compatibility Invariant:** Standalone `owo-printd` + `print/control.sock` and offline `--locked` builds remain unbroken.
- **Rollback / Fallback:** Stop `owod`; `owo-printd` serves `print/control.sock` and uses direct `mux_bridge.rs`.

#### 4C. `OwO-Workshop/owo-maker`
- **Changes:**
  - Replace duplicated framing, peer-auth, and UDS transport glue in `crates/owo-maker-ipc/` with `.owo-spec/crates/owo-ctl` (retaining Maker-specific policy/approval wrappers where needed for standalone mode).
  - Have `owo-maker serve` connect outbound to `owod.sock` (`service_id: "maker"`), register `owo_maker_*` abilities (`maker.version`, `maker.health`, toolchain/run commands), and handle `theme.set` / `config.changed` (never sending CAD/STEP/GLB/KiCad blobs over `owod.sock`).
  - Retain standalone `maker/control.sock` and verify `ui/tests/maker.test.mjs`.
- **Checklist (`owo-maker`):**
  - [ ] Sync `.owo-spec/` and deduplicate `crates/owo-maker-ipc/` onto `.owo-spec/crates/owo-ctl` (offline `--locked` green).
  - [ ] Register `AbilityManifest` and `health.report` with `owod.sock`; handle `theme.set` / `config.changed`.
  - [ ] Verify standalone `maker/control.sock` and `ui/tests/maker.test.mjs` pass with `owod` absent.
- **Compatibility Invariant:** Standalone `owo-maker serve` and all existing Maker CLI/UI tests remain unbroken.
- **Rollback / Fallback:** Stop `owod`; `owo-maker serve` continues serving `maker/control.sock` directly.

#### 4D. `OwO-Workshop/owo-harness`
- **Pre-Sync Requirement (Discovered in `owo-spec#41`):**
  - Before syncing `.owo-spec/crates/owo-ctl/` into `owo-harness`, update `owo-harness`'s `check-pins-and-lockfiles.py` to **exclude `.owo-spec/`** (because `.owo-spec/crates/owo-ctl/Cargo.toml` is a synced spec crate without its own `Cargo.lock` and must not be flagged as an unpinned workspace manifest).
- **Changes:**
  - Replace duplicated `tools/mcp/src/ipc.rs` with `.owo-spec/crates/owo-ctl` (which already ships the `#[cfg(target_os = "linux")]` `SO_PEERCRED` peer-auth path required by `owo-harness` Linux CI).
  - Update `tools/control-panel/src/main.rs` to resolve `owod.sock` first, then canonical `~/Library/Application Support/owo/mux/control.sock` (closing **GAP-2** in `owo-harness`).
- **Checklist (`owo-harness`):**
  - [ ] Exclude `.owo-spec/` in `check-pins-and-lockfiles.py` **before** running `sync-spec.sh`.
  - [ ] Sync `.owo-spec/` and replace `tools/mcp/src/ipc.rs` with `.owo-spec/crates/owo-ctl` (verify both macOS and Linux CI `--locked` builds).
  - [ ] Update `tools/control-panel/src/main.rs` off legacy `owo-mux/control.sock` (**GAP-2**).
- **Compatibility Invariant:** Both macOS and Linux CI jobs in `owo-harness` stay green with `--locked`.
- **Rollback / Fallback:** Revert `ipc.rs` swap or fall back to direct canonical `owo/mux/control.sock`.

---

## 5. Wave 4b — Deprecation Gate (`>= 1` Full Release Cycle)

Legacy shims and duplicated IPC code MUST NOT be deleted early. Retirement is gated on **all** of the following criteria holding simultaneously for **`>= 1` full tagged release cycle** across the OwO fleet:

1. **Fleet adoption complete:** `owo-control`, `owo-mux`, `owo-speak`, `owo-macros`, `owo-print`, `owo-maker`, `owo-hardware`, `owo-harness`, `owo-pixel`, `owo-engine`, and `owo-room` have each shipped at least one tagged release running on `owo-ctl/v2.0.0` (verified via `owo health --json` and `owo abilities --json`).
2. **All 3 audit gaps verified closed:**
   - **GAP-1:** `owo-print` running fail-closed `LOCAL_PEERTOKEN` via `.owo-spec/crates/owo-ctl`.
   - **GAP-2:** Zero remaining references to `~/Library/Application Support/owo-mux/control.sock` or `owo-speak/control.sock`.
   - **GAP-3:** Zero cold `owo-mux ctl ui open` subprocess spawns in `owo-control`; `OwO Mux` attaches to warm `ui.sock`.
3. **4-tier verification green:** All Tier 1–4 gates in [`VERIFICATION.md`](VERIFICATION.md) (including 1,000-seed Tier 3 soak, Tier 2 sim-to-real drift replay, and pre-release Tier 4 agent fuzzing) have passed with zero open P0/P1 findings.

### What Gets Retired at Wave 4b
- `owo-control/crates/owo-cli/src/ui_api.rs`: delete bespoke `propagate_theme_to_mux` and `propagate_theme_to_speak` hacks (all theme/config fan-out flows through `owod` `theme.set` / `config.changed` when `owod` is running, and through each product's local `kqueue` watcher on `~/.config/owo/owo.toml` when standalone).
- Legacy compat socket paths: remove `~/Library/Application Support/owo-mux/control.sock` and `~/Library/Application Support/owo-speak/control.sock` fallbacks across `owo-control`, `owo-mux`, and `owo-harness`.
- Duplicated `owo-ipc` copies: delete any remaining legacy `owo-ipc` transport/framing/peer copies in `owo-control`, `owo-print`, `owo-maker`, and `owo-harness`.

### What Is Permanently Retained (Pillar 1)
- Every product's canonical standalone `~/Library/Application Support/owo/<service>/control.sock` (and `hardware/broker.sock`), local `kqueue` `~/.config/owo/*.toml` hot reload, and on-disk `approvals/apr_*.json` verification remain permanently supported so **every OwO product works 100% standalone without `owod`**.

---

## 6. One-CLI Deprecation & Removal Policy

Under the One-CLI Architecture ([`CHARTER.md`](../../../CHARTER.md) Pillar 2 & Pillar 5; [`products/owo-control.md` §3b](../../../products/owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)), **`owo`** (`bin/owo`) is the single user-facing CLI on `$PATH` and **`owo mcp`** (`owo mcp`, `owo mcp --service <product>`, `owo mcp --profile {dev,maker,hardware}`) is the single user-facing MCP stdio entry point. Standalone per-product `$PATH` CLIs (`owo-mux`, `owo-speak`, `owo-print`, `owo-maker`, `owo-monitor`) and duplicate standalone `<product> mcp` stdio entry points are retired off `$PATH` into **`libexec/`** or **`.app/Contents/MacOS/`** across three waves:

| Wave | Scope | Placement & Deprecation Action |
|---|---|---|
| **Wave 1 (`owo-control`)** | `OwO-Workshop/owo-control` | Ship schema-driven `owo <service> <action> [--flag val]`, generated `owo <service> --help` / `owo <service> <action> --help`, offline `cache/abilities/<service_id>.json` support, cold-start activation, and `Formula/owo.rb` placing `bin/owo` on `$PATH` only (`libexec/{owod,owo-fetch,owo-hw-broker}`). Establish `owo mcp --service <product>` as the sole documented MCP stdio entry point. |
| **Wave 2 (Product Repos)** | `owo-mux`, `owo-speak`, `owo-macros`, `owo-print`, `owo-maker`, `owo-harness` | Ensure every product command is advertised in `AbilityManifest` / `service/describe` (`100%` parity via `owo <service> <action>`). Move internal daemons/helpers to `libexec/` (`owo-printd`, `owo-maker` daemon, `owo-monitor` TUI helper) or `.app/Contents/MacOS/` (`OwO Mux.app`, `OwO Speak.app` + `owo-core.xpc`, `OwO Macros.app`) to preserve macOS App Sandbox and TCC isolation. Emit a deprecation warning on any remaining legacy `<product> mcp` subcommand pointing callers to `owo mcp --service <product>`, then delete duplicate standalone MCP stdio loops once Wave 1 is live. |
| **Wave 3 (`homebrew-owo`)** | `OwO-Workshop/homebrew-owo` | Remove standalone per-product `$PATH` CLI shims (`owo-mux`, `owo-speak`, `owo-print`, `owo-maker`, `owo-monitor`) from formulae/casks so `bin/owo` is the sole OwO binary linked into Homebrew's `bin/`. Internal binaries install strictly into `libexec/` or `.app/Contents/MacOS/`. |

### Permanent Pillar 1 Retention (Standalone Fallback)
Retiring standalone `$PATH` CLIs and duplicate `<product> mcp` stdio bridges **never** removes Pillar 1 standalone operation:
- Every product's direct `0600` `AF_UNIX` `~/Library/Application Support/owo/<service>/control.sock` (and `hardware/broker.sock`) Service RPC v1 surface remains permanently supported.
- When `owod` is absent or stopped, both `owo <service> <action>` and `owo mcp --service <product>` fall back directly to `owo/<service>/control.sock` (and `cache/abilities/<service_id>.json` for offline `--help`), never requiring `owod` to be running.
