# `owod` Hub Daemon, Unified Command Router & Thin Facade Architecture (`owo-ctl/v1`)

**Status:** Normative (v1)  
**Target Implementation:** [`OwO-Workshop/owo-control`](../../../products/owo-control.md) (`crates/owod`, `crates/owo-cli`, `crates/owo-mcp`)  
**Wire Protocol:** [`SPEC.md`](SPEC.md) (`u32 BE` length-prefixed UTF-8 JSON over `0600` `AF_UNIX`, zero async runtime)  
**Shared Crate:** [`crates/owo-ctl`](../../../crates/owo-ctl/src/lib.rs)  
**Cross-References:** [`CHARTER.md`](../../../CHARTER.md), [`products/owo-control.md`](../../../products/owo-control.md), [`policies/security.md`](../../../policies/security.md), [`policies/apple-silicon-performance.md`](../../../policies/apple-silicon-performance.md), [Issue #44 — Centralized `owod` Update Orchestration](https://github.com/OwO-Workshop/owo-spec/issues/44)

---

## 1. Overview & Design Goals

`owod` (`dev.constdecimalserrno.owod`) is the **optional**, `launchd` socket-activated, zero-network (Zone B1) hub daemon for **The OwO Line**. It implements the server side of [`owo-ctl/v2.0.0`](SPEC.md) so that all installed OwO products (`OwO Mux`, `OwO Speak`, `OwO Macros`, `OwO Print`, `OwO Maker`, `OwO Hardware` / `owo-hw-broker`, `OwO Harness`, `OwO Pixel`, `OwO Engine`, `OwO Room`) share one live control plane, while turning **`owo mcp`**, **`owo ui`**, and **`owo` CLI** into thin facades over a single policy and discovery engine.

Normative invariants:
1. **Strictly optional (Pillar 1 Standalone-First):** Every OwO product and CLI subcommand MUST continue working 100% standalone when `owod` is not installed, not running, or unreachable.
2. **Zero idle footprint (Pillar 3 Apple Silicon):** Pure `kqueue` reactor with zero async runtime (`tokio`, `mio`, `async-std`, `smol`, `hyper`, `tonic` are banned). `0%` idle CPU and `0 MB` idle RAM when no peers or UI sessions are attached; `< 5 ms` wake on next `connect()`.
3. **Fail-closed Zone B1 (Pillar 2):** Zero network entitlements, mutual kernel peer authentication (`getpeereid` + `LOCAL_PEERTOKEN` + offline `Security.framework` + `LOCAL_PEERPID` PTY-ancestry), single-point `mcp-policy.toml`, and zero secrets or data-plane payloads over `owod.sock` (`RULE-036`).
4. **100% Agent-User Action Parity (Pillar 5):** Live `AbilityManifest` aggregation keeps `owo mcp` (`tools/list`), `owo <service> <action>` CLI dispatch + generated `--help`, `owo ui` (including the Control Console), and `owo abilities` in lockstep, gated by one Pillar 5 1-Click Micro-Approval Card engine.
5. **UX First (Pillar 6):** Self-healing `0700`/`0600` permissions, warm `owo ui` attachment without cold subprocess spawns, and plain-English recovery guidance on every error.

---

## 2. Optional `owod` Lifecycle (`dev.constdecimalserrno.owod`)

### 2.1 `launchd` LaunchAgent Plist Template

Installed at `~/Library/LaunchAgents/dev.constdecimalserrno.owod.plist` (`0644`, atomic `mktemp` + `rename(2)`). `owo daemon install` MUST call `ensure_socket_dir()` (`0700`, non-symlink) on `__OWO_RUNTIME_DIR__` and `__OWO_LOG_DIR__` **before** running `launchctl bootout` + `launchctl bootstrap gui/<uid>`, because `launchd` does not create missing parent directories with `0700`.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>dev.constdecimalserrno.owod</string>

  <key>ProgramArguments</key>
  <array>
    <string>__OWOD_BIN__</string>
    <string>--launchd</string>
    <string>--idle-timeout-secs</string>
    <string>120</string>
  </array>

  <key>Sockets</key>
  <dict>
    <key>OwoCtlSocket</key>
    <dict>
      <key>SockFamily</key>
      <string>Unix</string>
      <key>SockType</key>
      <string>Stream</string>
      <key>SockPathName</key>
      <string>__OWO_RUNTIME_DIR__/owod.sock</string>
      <key>SockPathMode</key>
      <integer>384</integer>
    </dict>
    <key>OwoUiSocket</key>
    <dict>
      <key>SockFamily</key>
      <string>Unix</string>
      <key>SockType</key>
      <string>Stream</string>
      <key>SockPathName</key>
      <string>__OWO_RUNTIME_DIR__/ui.sock</string>
      <key>SockPathMode</key>
      <integer>384</integer>
    </dict>
  </dict>

  <key>RunAtLoad</key>
  <false/>
  <key>KeepAlive</key>
  <false/>
  <key>ProcessType</key>
  <string>Standard</string>
  <key>ExitTimeOut</key>
  <integer>5</integer>
  <key>ThrottleInterval</key>
  <integer>1</integer>
  <key>StandardOutPath</key>
  <string>__OWO_LOG_DIR__/owod.out.log</string>
  <key>StandardErrorPath</key>
  <string>__OWO_LOG_DIR__/owod.err.log</string>
</dict>
</plist>
```

Normative plist rules:
- **`__OWOD_BIN__` resolves to `libexec/owod` (off `$PATH`):** Under the One-CLI layout ([`products/owo-control.md` §3b](../../../products/owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)), `Formula/owo.rb` installs `bin/owo` on `$PATH` only and places `owod` at `$(brew --prefix owo)/libexec/owod`. `owo daemon install` MUST resolve `__OWOD_BIN__` to the installed `libexec/owod` absolute path (never a `$PATH` symlink).
- **`SockPathMode` MUST be decimal `384` (`0o600`):** Property list `<integer>` values are decimal; writing `600` sets `0o1130` and fails `verify_socket_file()`.
- **`KeepAlive = false` and `RunAtLoad = false`:** Required so `owod` consumes `0%` CPU and `0 MB` RAM when idle and wakes on demand in `< 5 ms` upon the first `connect()` to `owod.sock` or `ui.sock`.
- **`SUN_LEN <= 103` byte guard:** Both `__OWO_RUNTIME_DIR__/owod.sock` and `__OWO_RUNTIME_DIR__/ui.sock` MUST satisfy [`SPEC.md` §2.1](SPEC.md#21-deterministic-socket-path-sun_len--103-bytes) (`<= 103` UTF-8 bytes). When `~/Library/Application Support/owo/owod.sock` exceeds `103` bytes, plist generation and all clients resolve to `<confstr(_CS_DARWIN_USER_TEMP_DIR)>/owo/{owod,ui}.sock` (never `/tmp` or untrusted `$TMPDIR`).

### 2.2 Socket Adoption (`launch_activate_socket`) & Ownership

When started with `--launchd`:
1. `owod` adopts both listening file descriptors via `libSystem.B.dylib` (`extern "C" { fn launch_activate_socket(name: *const c_char, fds: *mut *mut c_int, cnt: *mut usize) -> c_int; }`) for `"OwoCtlSocket"` and `"OwoUiSocket"`, freeing the returned `fds` buffer with `libc::free`.
2. Each adopted FD is configured with `O_NONBLOCK | FD_CLOEXEC`, verified via `verify_socket_dir()` (`0700`, non-symlink, `uid == geteuid()`) and `verify_socket_file()` (`0600`, `S_IFSOCK`, non-symlink, `uid == geteuid()`), and wrapped with `owns_socket_file = false`.
3. **Never unlink inherited sockets:** When `owns_socket_file == false`, `owod` MUST NOT call `unlink()` on `owod.sock` or `ui.sock` on idle exit, drain, or signal shutdown; `launchd` retains the listening FDs across restarts.

### 2.3 Non-`launchd` Fallback Activation (Dev / CI / Unregistered Installs)

When `dev.constdecimalserrno.owod` is not bootstrapped in `launchd`:
- Standalone products MUST NOT auto-spawn `owod` (Pillar 1).
- `owo` CLI (or `owo daemon start`) MAY optionally spawn `owod --idle-timeout-secs 120` detached (`process_group(0)`) under an exclusive `flock(LOCK_EX | LOCK_NB)` on `.owod.lock` (`0600`) to prevent concurrent spawn storms.
- In self-bound mode (`owns_socket_file = true`), `owod` binds under `umask(0o077)` + `chmod(0o600)`, records `bound_ino = stat(path).st_ino`, and unlinks on exit **only** if `stat(path).st_ino == bound_ino`.

### 2.4 Pure `kqueue` Reactor Architecture (`0%` Idle CPU)

`owod` runs a single-process, zero-async-runtime `kqueue` reactor on macOS (`aarch64-apple-darwin`), eliminating all `20–25 ms` sleep-polling `accept()` loops:

| `kqueue` Filter | Target / Ident | Purpose & QoS |
|---|---|---|
| `EVFILT_READ` | `owod.sock` FD, `ui.sock` FD, optional ephemeral `127.0.0.1:0` TCP FD | Instant `< 5 ms` non-blocking `accept()` (`QOS_CLASS_USER_INITIATED`) |
| `EVFILT_READ` | Connected peer & UI stream FDs | Incremental `u32 BE` frame decode (`FrameDecoder`) / HTTP-over-UDS parse |
| `EVFILT_WRITE` | Connected stream FDs (armed only when outbound queue non-empty) | Non-blocking flush; `EV_DISABLE` immediately when drained; evict on `WRITE_TIMEOUT` (`2 s`) |
| `EVFILT_VNODE` | `~/.config/owo/` dir FD (`O_EVTONLY \| O_DIRECTORY \| O_NOFOLLOW \| O_CLOEXEC`) | `< 5 ms` hot reload with `2 ms` trailing debounce + `(ino, mtime, blake3)` echo suppression (`QOS_CLASS_UTILITY`), emitting `config.changed` and per-service `config.<service_id>.changed` |
| `EVFILT_VNODE` | `$(brew --prefix)/share/owo/components/` dir FD + LaunchServices / `.app` bundle `Contents/Resources/owo-component.json` manifests (`O_EVTONLY \| O_NOFOLLOW \| O_CLOEXEC`) | Live drop-in component discovery emitting `registry.changed` so `owo mcp` refreshes `tools/list` and the Master UI shell updates its sidebar live (`QOS_CLASS_UTILITY`) |
| `EVFILT_SIGNAL` | `SIGTERM`, `SIGINT`, `SIGHUP` (masked via `pthread_sigmask`) | Deterministic graceful drain / config reload inside the reactor |
| `EVFILT_PROC` | Registered peer PIDs (`NOTE_EXIT`) | Instant dead-peer reaping and automatic `StateTable` cleanup (emitting `state.delta` with `removed: true`) without waiting for `45 s` `LIVENESS_TIMEOUT` |
| `EVFILT_USER` | `WAKE_IDENT` | Completion wakeups from bounded `QOS_CLASS_USER_INITIATED` worker pool (4 threads) running blocking helpers (`owo-fetch`, `codesign`, `tccutil`) so the reactor never blocks |
| `EVFILT_TIMER` | `IDLE_IDENT` (`EV_ONESHOT`, default `120_000 ms`) | Armed **only** when `active_peers == 0 && active_ui_sessions == 0 && active_loopback_tcp == false`; deleted (`EV_DELETE`) on any `accept()` |

### 2.5 `owod` Lifecycle State Machine

```text
               connect(owod.sock | ui.sock)
  +-----------+   (< 5 ms launchd wake)    +----------+
  | COLD_IDLE | -------------------------> | STARTING |
  | (0% CPU,  |                            | adopt FDs|
  |  0 MB RAM)|                            | load cfg |
  +-----------+                            +----------+
        ^                                       |
        | exit(0)                               | ready
        | (never unlink launchd sockets)        v
  +-----------+                            +----------+
  |  EXITING  | <------------------------- |  ACTIVE  | <--- accept() ---+
  +-----------+   idle timer expired       | serving  |                  |
        ^         (0 peers, 0 UI)          +----------+                  |
        |                                    |      |                    |
        | grace elapsed /                    |      | peers == 0 &&      |
        | inflight == 0                      |      | ui_sessions == 0   |
        |                                    |      v                    |
  +-----------+   update.drain / SIGTERM     | +------------+            |
  | DRAINING  | <----------------------------+ | IDLE_ARMED | -----------+
  +-----------+   / version_mismatch           | (120s tmr) |
                                               +------------+
```

State transitions:
1. **`COLD_IDLE` -> `STARTING`:** `launchd` spawns `owod --launchd` on the first `connect()`. `owod` adopts `OwoCtlSocket` and `OwoUiSocket`, verifies `0700`/`0600` permissions, loads `~/.config/owo/owo.toml` and fail-closed `~/.config/owo/mcp-policy.toml`, and enters `ACTIVE`.
2. **`ACTIVE` -> `IDLE_ARMED`:** When the last `owod.sock` peer disconnects and zero `owo ui` sessions remain (including ephemeral loopback tabs), `owod` arms `EVFILT_TIMER` (`IDLE_IDENT`, default `120 s`).
3. **`IDLE_ARMED` -> `ACTIVE`:** Any new `accept()` immediately deletes `IDLE_IDENT` and resumes `ACTIVE`.
4. **`IDLE_ARMED` -> `EXITING` -> `COLD_IDLE`:** When `IDLE_IDENT` fires with zero attached peers and zero UI sessions, `owod` flushes audit logs, closes its kqueue FD, and exits `0` without unlinking `launchd` sockets.
5. **`ACTIVE` | `IDLE_ARMED` -> `DRAINING` -> `EXITING`:** Triggered by `SIGTERM`, `owo daemon drain`, `owo-update` / `owo-ship`, or CLI version-mismatch detection.

### 2.6 Graceful Drain & Handoff Contract (`owo update` / `owo-ship` / `brew upgrade`)

Coordinates with centralized fleet update orchestration (§3.4: verify-before-touch, busy-product refusal, atomic swap + health rollback, `owod` self-update **last**):

1. **Pre-swap verification:** Zone B3 verifies SHA-256, SLSA Sigstore `.sigstore.json`, Developer ID Team ID, dual-stapled notarization, and zero-network entitlements (or signed local `dev` `.play-kit` manifest) **before** touching disk, then atomically swaps the `owod` binary via `rename(2)`.
2. **Drain trigger:** The updater (or `owo` CLI on detecting `hello.daemon_version != own_version` or `hello.protocol_compat != "current"`) sends `update.drain` (`{ target_version, deadline_ms }`, default `2000 ms`, capped below `ExitTimeOut = 5 s`) or `SIGTERM`.
3. **Peer notification:** `owod` transitions to `DRAINING`, stops accepting new non-health RPCs (returning `UNAVAILABLE` with `retryable: true`), and broadcasts `hub.draining` (`{ target_version, reason: "self_update" | "daemon_drain" | "version_mismatch", deadline_ms, reconnect_after_ms: 150, handoff_mode: "launchd_fd" }`, plus legacy `ctl.evicted` `{ reason: "hub_draining", reconnect_after_ms: 150 }` for compatibility) to every connected product.
4. **In-flight completion:** `owod` waits up to `deadline_ms` for in-flight `req` frames to complete, then closes peer streams cleanly and exits `0` **without unlinking** `owod.sock` or `ui.sock`.
5. **Zero-drop handoff:** Because `launchd` holds the listening socket FDs open across the exit, reconnecting products (`100–250 ms` jittered delay) never observe `ECONNREFUSED`. `launchd` immediately spawns the newly swapped `owod` binary on the first `connect()`, and each product re-sends idempotent `hello` + `register` to reconstruct `owod`'s in-memory registry.

### 2.7 Pillar 1 Standalone-First Fallback (Mandatory for Products)

Every OwO product MUST treat `owod` as strictly optional:
- **Boot without `owod`:** If `owod.sock` does not exist or refuses connections, the product boots normally, watches `~/.config/owo/*.toml` via its own local `kqueue` watcher, serves its direct `0600` `AF_UNIX` `control.sock` (migrating onto unified `owo-ctl/v2` framing + SemVer handshake per [`MIGRATION.md`](MIGRATION.md)), and verifies on-disk `~/Library/Application Support/owo/approvals/apr_*.json` for Pillar 5 Micro-Approvals.
- **Zero-polling discovery:** When `owod.sock` is absent, the product's background `QOS_CLASS_UTILITY` `owo-ctl` client watches `~/Library/Application Support/owo/` with `EVFILT_VNODE` (`0%` idle CPU, zero timer polling) until `owod.sock` appears.
- **Reconnect backoff & security halt:** On transient disconnect/EOF, reconnect using jittered exponential backoff (`250 ms`..`10 s`, or `100–250 ms` after `ctl.evicted` `"hub_draining"`). On security violations (`InsecurePermissions`, `SymlinkRefused`, `PeerUidMismatch`, `PeerAuth`), transition to fail-closed `SecurityHalted` (no retry loop) and emit a single plain-English diagnostic.

---

## 3. Live Ability Aggregation & Unified Command Router

### 3.1 Authoritative In-Memory State (Zero Crash-Corruptible `running.json`)

`owod` keeps all live fleet state strictly in memory across six authoritative tables (100% reconstructed via `hello` + `register` + drop-in component manifests on restart):

| Table | Key | Contents & Source of Truth |
|---|---|---|
| **`Registry`** | `service_id` | Live connection handle, kernel-attested `VerifiedPeer` (`euid`, `egid`, `pid`, `pidversion`, `audit_token`, `code_signing` [`signing_identifier`, `team_identifier`], `origin`), `version`, `instance_id`, `direct_socket_path`, `capabilities[]`, live `AbilityManifest` (`commands[]`, `events[]`, `surfaces[]`), and verified drop-in component manifest metadata (`Contents/Resources/owo-component.json` / `share/owo/components/<service_id>.json`, watched via `EVFILT_VNODE` -> `registry.changed`). |
| **`HealthTable`** | `service_id` | Latest `health.report` (`status`: `starting \| healthy \| degraded \| error \| stopping`, `uptime_secs`, `subsystems[]`, `heartbeat_age_ms`, `ui_hang_count`, `last_error`), merged with verified drop-in component manifest discovery to synthesize `offline` for installed-but-stopped products. |
| **`ConfigGeneration`** | `file` (`^[a-z0-9][a-z0-9_-]{0,31}\.toml$`) | Monotonic `config_rev: u64`, per-file `blake3` digest, and active `theme_preset` (`themes/themes.json` 9-preset enum) maintained by `owod`'s `EVFILT_VNODE` watcher on `~/.config/owo/`. Backs policy-gated `config.get` and per-service `config.<service_id>.changed` fan-out (with dynamic validation against each component's signed `config_schema_path`). |
| **`UpdateInventory`** | `service_id` | Zone B1 zero-network inventory: `installed_version`, last explicit check metadata (`available_version?`, `checked_at_unix_ms?`, `source: "owo-fetch" \| "homebrew" \| "none"`), and live `readiness` (`ready \| busy \| draining`, `busy_reason?`). |
| **`EventBus`** | `topic` / `conn_id` | Open-world pattern-validated topic subscriptions (`^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*){1,3}$`, strict namespace ownership: product `X` emits only declared `X.*`, hub reserves `ctl.*`, `registry.*`, `config.*`), policy-gated on `event.subscribe` via `mcp-policy.toml` + `CallerOrigin`, bounded 64-frame per-subscriber event lane, latest-wins coalescing for `theme.set`, `config.changed`, and `state.delta`, and `event.lagged` drop counters. |
| **`StateTable`** | `(service_id, key)` | Retained live metadata-only state entries (`summary_state?` in `idle \| thinking \| working \| happy \| alert \| sleeping`, `payload <= 4_096` B `RULE-036`-scanned, latest-wins per `(service_id, key)`), populated via `state.publish`, auto-cleared on disconnect or `EVFILT_PROC` `NOTE_EXIT` (emitting `state.delta` with `removed: true`), and exposed via policy-gated `state.get` and `state.watch` (`mcp-policy.toml` + `CallerOrigin`). |

### 3.2 `abilities.get` Aggregation & Optional Offline Schema Cache

- **Live products (`online: true`):** `owod` returns the exact `AbilityManifest` last registered by each connected product via `register` (`hello.schema.json#/$defs/registerParams`), including `version`, kernel-verified `pid`, `capabilities[]`, `commands[]`, `events[]`, and `surfaces[]`.
- **Installed-but-stopped products (`include_offline: true`):** `owod` MAY merge cached manifests for installed drop-in component products (`Contents/Resources/owo-component.json` / `share/owo/components/<service_id>.json`) whose daemon is not currently connected, read from `0600` non-symlink files at `~/Library/Application Support/owo/cache/abilities/<service_id>.json` (written atomically by `owod` on each valid `register`, validated against `abilities.schema.json`). Offline entries MUST set `"online": false` and omit `pid`. These cached manifests also power offline **`owo <service> --help`** and **`owo <service> <action> --help`** when the owning service (or `owod` itself) is stopped.
- **Single-service filter:** When `params.service_id` is supplied, `owod` returns at most one record matching that `service_id` (or an empty `products: []` array if unknown/offline and `include_offline: false`).

### 3.3 `command.invoke` Routing, `mcp-policy.toml` & Pillar 5 Micro-Approvals

Every `command.invoke` request (`command.schema.json`) executes this exact fail-closed pipeline in one place inside `owod`:

1. **Parse & schema check:** Split `command` into `(<service_id>, <action>)`. Reject malformed names (`INVALID_PARAMS`), unknown or offline targets (`UNAVAILABLE`), or unknown actions (`METHOD_NOT_FOUND`). Validate `arguments` against the target's registered `CommandSpec.input_schema` and enforce `MAX_FRAME_BYTES` (`262_144` B) and `MAX_JSON_DEPTH` (`64`).
2. **Zero-secrets gate (`RULE-036`):** Scan `arguments` for secret patterns (`owo_config::secrets::scan_json_for_secrets`). Any match fails closed immediately with `SECRET_REJECTED` without echoing the matched text.
3. **Peer origin & opt-in PTY-ancestry gate:** Inspect the caller's kernel-attested `CallerOrigin` (`Product`, `HumanUi`, `LocalCli`, `AgentMcp`, `PtyDescendant`). `PtyDescendant` callers (any process descending from a registered `OwO Mux` PID via `PROC_PIDTBSDINFO`, 64-hop cap) are tagged with `CallerOrigin::PtyDescendant` and rejected with `PTY_ANCESTRY_DENIED` only when `services.<id>.deny_pty_descendants = true` is opted into in `~/.config/owo/mcp-policy.toml` (default: `false`).
4. **`mcp-policy.toml` evaluation (Start-Free Default + `0644` Self-Healing + Fail-Closed Integrity):** Load/cache `~/.config/owo/mcp-policy.toml` (`0600`, `O_NOFOLLOW`). When `mcp-policy.toml` is absent, every service and action resolves to `"allow"` with zero approval prompts. For an **existing** same-UID, non-symlink regular file whose permissions drifted to `0644` (or other group/world-readable modes without group/world write bits), `owod` auto-heals via `chmod 0600` (with a warning log) and evaluates normally. If an **existing** policy file is symlinked (`O_NOFOLLOW`), foreign-UID, non-regular, group/world-writable (`mode & 0o022 != 0`), or corrupt/schema-invalid TOML, `owod` fails closed to `"deny"` across all services (`fail_closed_on_invalid: true`). Evaluate the 6-layer precedence (`profile.tool_denylist` > `profile.actions` > stricter of top-level `actions` / `services.<id>.actions` [`deny > prompt-user > allow`] > `profile.services.<id>` > `services.<id>.mode` > `default_action` [`"allow"`]) combined with `CommandSpec.risk_tier` (`read_only | write | privileged | physical`). `CommandSpec.requires_approval` is **advisory UI metadata only** and MUST NOT force prompts or override `"allow"`:
   - **`deny`, `tool_denylist`, or non-`read_only` command under `read-only`:** Return `POLICY_DENIED`.
   - **`prompt-user` (opt-in via `mcp-policy.toml`):**
     - If `approval_token` is absent: enforce per-PID approval staging rate limit (`5 cards/min`, `64` global pending max -> `RATE_LIMITED`), stage a Pillar 5 `ApprovalCard` (`apr_<32 hex>` via `arc4random_buf`, `600 s` TTL, bound to `command + sha256(canonical_arguments) + caller_audit_token_hash`, `high_risk` flag for optional `LAContext` Touch ID when `require_touch_id = true`), emit `event.emit` on `control.approval.staged`, and return `ok: false` with `code: "APPROVAL_REQUIRED"`, `approval_id`, and `data: { ui_surface: "approve", expires_at_secs: 600, high_risk }`.
     - If `approval_token` is present: verify signature/binding (`command`, `sha256(canonical_arguments)`, caller `audit_token_hash`, `60 s` token TTL, unused). Atomically consume the single-use token before forwarding (replay or mismatch fails closed with `UNAUTHORIZED`).
   - **`allow`, or `read-only` with `risk_tier == read_only`:** Proceed directly to forward with zero escalation.
5. **Forward & bound response:** Forward `command.invoke` over the target product's persistent `owod.sock` connection using an even daemon-initiated `req.id` (`2, 4, 6, ...`), bounded by `timeout_ms` (default `2_500 ms`, cap `30_000 ms`; long jobs such as 3D slicing or CAD exports declare `async_job: true`, return a `job_id` immediately, and use `job.status`, `job.cancel`, and `<service_id>.job.progress` with typed `ArtifactRef` results). Scan response for secrets (`RULE-036`), enforce `<= 262_144` B, and return `CommandInvokeResult` (`{ command, service_id, duration_ms, output }`).
6. **Redacted audit & live console publish:** Append a redacted JSONL entry (`ts_ms`, `pid`, `pidversion`, `signing_id`, `origin`, `command`, `decision`, `approval_state`, `duration_ms`, `ok`, `error_code?`, `bytes`) to `~/Library/Application Support/owo/mcp/audit.jsonl` (`0600`) and push a redacted summary frame to the `owo ui` Control Console ring buffer (§4.2).
7. **Policy-gated brokered reads, writes & peer-scoped approval store:** `state.get`, `state.watch`, `config.get`, `config.set`, `config.validate`, `component.{list,start,stop,restart}`, `ui.{open,active_surface}`, `job.{status,cancel}`, and `event.subscribe` MUST pass through the exact same `~/.config/owo/mcp-policy.toml` + `CallerOrigin` + `RULE-036` gate. Staged Pillar 5 Micro-Approval Cards are persisted in the single hub-owned `~/Library/Application Support/owo/approvals/` store (`0700`/`0600`, with Pillar 1 per-product fallback when `owod` is absent), and `approval.status` / `approval.cancel` strictly enforce `audit_token_hash` peer-scoping (rejecting cross-peer callers with `POLICY_DENIED`).

### 3.4 Centralized Update Orchestration (`update.check`, `update.prepare`, `update.drain`, `update.apply`, `hub.draining`)

All OwO product updates flow through `owo-control` / `owod` via one unified `owo update` command (and matching `owo ui install` / `owo mcp` actions), eliminating ad-hoc per-app updaters and guaranteeing safe, ordered drains and automatic rollback across the fleet.

#### Update State Machine

```text
  +------+  update.check   +----------+  update.apply (mcp-policy.toml)
  | IDLE | --------------> | CHECKING | ------------------------------+
  +------+                 +----------+                               |
     ^                                                                v
     |                                                          +-----------+
     | (dry_run / all up to date)                               | PREPARING | (update.prepare -> running apps)
     +----------------------------------------------------------+-----------+
     |                                                                | ready: true (or force: true)
     |                                                                v
     | (verify failed -> abort, zero apps touched)              +-----------+
     +<-------------------------------------------------------- | VERIFYING | (Zone B2 owo-fetch + Zone B3 SHA-256
     |                                                          +-----------+  + Dev ID/notarization/dev manifest)
     |                                                                | verified
     |                                                                v
     | (drain timeout -> abort target, keep old binary)         +-----------+
     +<-------------------------------------------------------- | DRAINING  | (update.drain deadline_ms)
     |                                                          +-----------+
     |                                                                | flushed & exited
     |                                                                v
     |                                                          +-----------+
     |                                                          | SWAPPING  | (atomic backup + rename(2) + relaunch)
     |                                                          +-----------+
     |                                                                |
     |                                                                v
     |   reconnect target_version + healthy   +---------------+  +---------------+
     +<-------------------------------------- |   COMMITTED   |<-| HEALTH_VERIFY |
     |                                        +---------------+  +---------------+
     |                                                                | fail / timeout
     |   restore backup + relaunch old        +---------------+       |
     +<-------------------------------------- | ROLLING_BACK  |<------+
                                              +---------------+
```

#### Normative Orchestration Invariants
1. **Version & Channel Diff (`update.check`):**
   - Aggregates live registered versions from every connected product (`register`/`health.report`) plus installed-but-stopped binaries discovered on disk via verified drop-in component manifests (`Contents/Resources/owo-component.json` and `share/owo/components/<service_id>.json`).
   - Compares against the configured channel (`release` | `homebrew` | optional local `dev` `.play-kit` manifest) and returns per-service `diffs[]` (`current_version`, `target_version`, `channel`, `sha256`, `requires_restart`, `blocked_reason?`).
   - `mode: "cached"` is pure Zone B1 (zero network); `mode: "explicit_user"` delegates strictly to one-shot Zone B2 `owo-fetch` + Zone B3 offline verification on explicit human action (never background-polled).
2. **Policy & Confirmation Gate (`update.apply`):**
   - `update.apply` is governed by `~/.config/owo/mcp-policy.toml` (default `"allow"` executes directly; users who want interactive confirmation opt into `prompt-user` on `control` or `owo_control_apply_update`).
   - **When `prompt-user` is configured:** `LocalCli` callers use interactive TTY confirmation or `--yes` (`confirmed: true`); `HumanUi` / `AgentMcp` callers require a single-use Pillar 5 Micro-Approval Card token (`approval_token: "apr_..."`) bound to the exact update plan (`components`, `channel`, `force`), returning `APPROVAL_REQUIRED` (staging a card at `owo ui approve`) or `UNAUTHORIZED` if missing/invalid.
   - `dry_run: true` skips draining and swapping, returning the computed deterministic `order` and `outcome: "planned"` items.
3. **Busy-Product Protection (`update.prepare`):**
   - Before draining any running product, `owod` sends `update.prepare` (`{ target_version, force }`).
   - A product busy with an uninterruptible user workflow replies `{ ready: false, busy_reason: "active_print_job" | "active_dictation" | ..., retry_after_ms }`.
   - Unless `force: true` was explicitly confirmed, `owod` MUST record `outcome: "refused_busy"` for that service and MUST NOT drain or kill it.
4. **Verify-Before-Touch (Zone B2 -> Zone B3):**
   - `owod` downloads (via one-shot Zone B2 `owo-fetch`) and cryptographically verifies every target artifact in Zone B3 (**SHA-256** matching `diffs[].sha256`, macOS **Developer ID code signature**, **dual-stapled Apple notarization**, and **zero-network entitlements lint** — or signed local `dev` `.play-kit` manifest) **before** sending `update.drain` to any running product. Any verification failure aborts cleanly with zero running apps disturbed.
5. **Graceful Drain (`update.drain`):**
   - `owod` sends `update.drain` (`{ target_version, deadline_ms }`, `500..=60_000` ms) so each product flushes durable state (`OwO Mux` saves `sessions.json`, `OwO Speak` finishes/commits current utterance, closes sockets) and exits cleanly within `deadline_ms`.
   - If a product fails to drain before `deadline_ms` expires, `owod` aborts the swap for that product (`outcome: "failed"`, `reason: "drain_timeout"`) without corrupting on-disk state.
6. **Atomic Swap, Health Verification & Automatic Rollback:**
   - `owod` stages the previous binary/`.app` to a sibling backup path on the same APFS volume, atomically swaps the verified new artifact via `rename(2)`, and relaunches the target.
   - `owod` waits for the relaunched product to reconnect on `owod.sock` (`hello` + `register` + `health.report`) reporting `version == target_version` and `status == "healthy"` within the health verification deadline.
   - If the relaunched product crashes, reports `error`/`degraded`, reports the wrong version, or times out, `owod` automatically swaps the previous backup back into place, relaunches it, and returns `outcome: "rolled_back"` (`rolled_back: true`).
7. **Deterministic Ordering (`owod` Last):**
   - `owod` always computes and executes updates in strict dependency order:
     1. **Leaf products first:** `speak`, `macros`, `print`, `maker`, `harness`, `hardware` / `owo-hw-broker`, `pixel`, `engine`, and `room` (when present).
     2. **Cockpit next:** `mux` (`OwO Mux.app` flushes `sessions.json` and restarts).
     3. **Hub daemon last:** `owod` updates itself **last** by broadcasting `hub.draining` (`{ target_version, reason: "self_update", deadline_ms, reconnect_after_ms: 150, handoff_mode: "launchd_fd" }`), atomically swapping its binary, and exiting `0` without unlinking `launchd`-managed sockets so `launchd` performs a zero-drop bound-FD handoff (§2.6).

#### Unified `owo update` Flow (CLI, UI & MCP)
- **CLI:**
  - `owo update --check [--channel release|homebrew|dev] [--json]` -> `update.check` (`mode: "explicit_user"`).
  - `owo update [<service>...] [--channel release|homebrew|dev] [--dry-run] [--yes] [--force] [--json]` -> `update.check` + interactive confirmation (or `--yes`) -> `update.apply`.
- **UI (`owo ui install`):** Displays the live `update.check` diff table (current vs target version, channel, SHA-256 badge, `blocked_reason`), and clicking *Update* stages/consumes a Pillar 5 Micro-Approval Card (`owo ui approve`) before invoking `update.apply`.
- **MCP (`owo mcp`):** `owo_control_check_updates` maps to `update.check`; `owo_control_apply_update` maps to `update.apply` and obeys `~/.config/owo/mcp-policy.toml` (executes directly under default `allow`, or stages a 1-click Micro-Approval Card when opted into `prompt-user`).

---

## 4. Thin Facades

### 4.1 `owo mcp` — Thin MCP Stdio Facade

`owo mcp` (`~2 MB` `arm64`, `< 5 ms` cold start, Zone B1 zero-network) becomes a thin JSON-RPC 2.0 stdio adapter over `owod.sock`, eliminating duplicated MCP servers and policy engines across product repos:

| MCP Stdio Operation | `owod` Translation (`owo-ctl/v1`) |
|---|---|
| `initialize` | Connects to `owod.sock` (`role: "client"`, `hello`), subscribes to registry/ability updates. |
| `tools/list` | Calls `abilities.get` (`include_offline: false`), filters by `--service <id>` or `--profile {dev,maker,hardware}` and `mcp-policy.toml` visibility, and maps each `CommandSpec` `<service_id>.<action>` to canonical underscore MCP wire name **`owo_<service_id>_<action>`** (`inputSchema` = `CommandSpec.input_schema`). |
| `notifications/tools/list_changed` | Emitted automatically on stdout whenever `owod` emits `registry.changed` (product registered, disconnected, updated its `AbilityManifest`, drop-in component manifest added/removed, or `owo-hw-broker` USB/HID hotplug). |
| `tools/call` | Translates `owo_<service_id>_<action>` -> `command.invoke` (`{ command: "<service_id>.<action>", arguments, approval_token? }`). `owod` executes single-point `mcp-policy.toml` evaluation (default `allow`; opt-in `read-only` / `prompt-user` / `deny` and opt-in `deny_pty_descendants`). On `APPROVAL_REQUIRED`, `owo mcp` returns a structured tool result containing `approval_id` and `owo ui approve` guidance. |

**Standalone fallback (Pillar 1):** If `owod.sock` is absent or unreachable, `owo mcp` falls back seamlessly to direct drop-in component manifest discovery (`Contents/Resources/owo-component.json` + `share/owo/components/<service_id>.json`) + per-service `0600` `control.sock` Service RPC v1 (`service/describe` + `tools/call`) with local `mcp-policy.toml` enforcement.

### 4.2 `owo ui` — One Master UI Shell, Warm `ui.sock` Attachment & Control Console

#### One Master UI Shell, `ui_surface.bundle_dir` Mounting & Warm `ui.sock` Attachment
1. **Inside `OwO Mux.app` (0 TCP ports):** `OwO Mux`'s `WKURLSchemeHandler` (`owo-ui://`) connects directly to `owod`'s `launchd`-managed `ui.sock` (`0600` `AF_UNIX`). This eliminates cold `owo ui serve-socket` subprocess spawning and `40 ms` readiness polling.
   - **Peer auth upgrade:** Replaces the legacy `peer.pid == parent_id()` orchestrate check (which fails under PID 1 `launchd`) with `peer.pid == registered_mux_pid` verified via `LOCAL_PEERTOKEN` + offline `Security.framework` + `is_pid_descendant_of()` anti-PTY check.
2. **One Master UI Shell routing (`owo ui` & `owo ui <surface>[/<path>]`):** `owo ui` connects to `owod.sock`.
   - **`owo ui` (no args)** opens the single unified **OwO Master UI Shell** whose sidebar/navigation is dynamically populated from verified drop-in component manifests (`Contents/Resources/owo-component.json` and `share/owo/components/<service_id>.json`) paired with live `StateTable` 6-state badges (`state.watch` / `state.delta`: `idle | thinking | working | happy | alert | sleeping`) and updated live on `registry.changed`.
   - **`owo ui <surface>[/<path>]`** validates `<surface>` against open-world `{built-ins: config, install, approve} ∪ {verified registered component surfaces matching ^[a-z0-9][a-z0-9_-]{0,31}$}` (failing closed on unknown/unregistered surfaces) and deep-links directly into that mounted panel/route inside the Master UI Shell.
   - **Dynamic component panel mounting (`ui_surface.bundle_dir`):** `owod` / `owo-control` is the sole UI host, mounting each installed component's verified `ui_surface.bundle_dir` (non-symlink, inside the signed `.app` bundle or verified Homebrew prefix) as a panel/route inside the Master UI Shell under strict CSP — zero product-private web servers.
   - `owo ui <surface>[/<path>]` and programmatic callers invoke the hub-level **`ui.open`** (`{ surface, path?, query? }`) RPC (and query focus via **`ui.active_surface`**). If `OwO Mux` is registered (and `--browser` was not passed), `owod` routes `ui.open` to `OwO Mux`'s live `owod.sock` stream (`mode: "mux_webview"`) — eliminating subprocess spawns, hardcoded `mux.open_ui_surface` client coupling, and `15 ms` wait loops.
   - Otherwise (outside `OwO Mux` or with `--browser`), `owod` lazily binds an ephemeral `127.0.0.1:0` loopback socket inside its `kqueue` reactor guarded by `ui_guard.rs` (`Origin`/`Host` loopback allowlist, per-session 32-hex `X-OwO-Token`, `64 KiB` body / `64` JSON depth caps), returns the URL in `< 2 ms`, and closes the TCP listener on `/api/bye` or idle timeout (returning to **0 TCP ports**).
   - If `owod` is absent/unreachable, `owo ui` falls back to its in-process `UiLoopbackServer` (Pillar 1).
3. **Instant Theme & Config Fan-Out:** Changing `[theme].preset` or any `~/.config/owo/<configFile>` via `owo ui` invokes `theme.set` or atomic `owo-config-core` write inside `owod`, which fans out `theme.set` / `config.changed` / `config.<service_id>.changed` to all connected products and open WebViews in `< 5 ms` without probing per-product sockets.

#### Built-in Control Console / Mini-Terminal Panel (`owo ui config`)

The OwO Control view (`owo ui config`) MUST include a built-in **Control Console / Mini-Terminal** panel styled with `.owo-spec/ui-kit/` and `.owo-spec/themes/` supporting two toggleable modes:

1. **Default Mode — Live Command I/O Stream:**
   - Streams a live, redacted control-plane feed of `owo-ctl/v1` commands and responses flowing through `owod`, backed by a bounded in-memory ring buffer in `owod` (default `256` entries; zero plaintext argument persistence on disk) delivered to `owo ui` over `ui.sock` (or the authenticated loopback session).
   - Every stream row displays:
     - `ts_ms` (wall/monotonic timestamp), `req_id`, and `method` (`command.invoke`, `abilities.get`, `health.get`, `state.publish`, `state.get`, `state.watch`, `config.get`, `theme.set`, `config.changed`, `update.status`, `update.check`, `update.prepare`, `update.drain`, `update.apply`, `hub.draining`, `register`).
     - Target `service_id` and namespaced `command` (e.g. `mux.open_session`, `speak.health`, `print.status`).
     - `caller_origin` badge (`HumanUi`, `LocalCli`, `AgentMcp`, `Product`, `PtyDescendant`).
     - Latency (`duration_ms`), outcome (`ok` or stable error `code`), and `approval_state` (`direct` | `staged` | `approved` | `denied`).
   - **Strict `RULE-036` & Control-Plane Redaction:**
     - Secret-matching strings and sensitive keys (`token`, `approval_token`, `secret`, `password`, `api_key`, `access_code`, `authorization`) are scrubbed to `"[REDACTED]"` **before** entering the ring buffer.
     - Data-plane payloads (raw transcripts, PTY scrollback, audio PCM, camera JPEGs, CAD/firmware blobs) never traverse `owod.sock` and never appear in the console.
     - Optional redacted metadata previews (e.g. top-level key names or bounded non-sensitive status fields) MUST be hard-capped at `<= 512` bytes per entry.

2. **Interactive Send Mode (Toggleable):**
   - A single mode toggle switches the panel between **Live Stream** (default) and **Interactive Send** (or split view with composer pinned at the bottom).
   - Allows the human user to compose and dispatch `command.invoke` calls directly from the UI (e.g. `mux.open_session`, `speak.health`, `print.status`, `*.version`) with live autocomplete populated from `owod`'s `abilities.get` `CommandSpec` catalog and inline JSON argument validation against `CommandSpec.input_schema`.
   - **Identical Trust-Boundary Gate (Zero Bypass):** Interactive Send submits `POST /api/console/invoke` (guarded by `ui.sock` peer auth or `X-OwO-Token` + `ui_guard.rs`), which routes into `owod`'s **exact same** `command.invoke` pipeline (§3.3) with `CallerOrigin::HumanUi`:
     - Enforces `mcp-policy.toml`, `RULE-036` secret scanning, and `CommandSpec` schema validation identically to CLI and MCP callers.
     - When a command resolves to `prompt-user` under `~/.config/owo/mcp-policy.toml`, `owod` returns `APPROVAL_REQUIRED` with `approval_id`, and the console renders a direct 1-click jump to the staged Pillar 5 Micro-Approval Card (`owo ui approve`) — never bypassing configured policy.
   - **Zero Shell Execution:** Interactive Send is strictly a typed `owo-ctl/v1` `command.invoke` dispatcher; it MUST NEVER spawn a shell (`/bin/sh`, `zsh`) or `eval` arbitrary strings.

### 4.3 `owo` CLI — One-CLI Thin Facade & Dual-Stack Fallback Rules

| CLI Command | Primary Path (`owod.sock`) | Dual-Stack Fallback (when `owod` absent/unreachable) |
|---|---|---|
| `owo <service> <action> [--flag val] [--args '<json>'] [--approval-token <apr_...>] [--timeout-ms <n>] [--no-start] [--json]` | `abilities.get` (coerce flags from `CommandSpec.input_schema`) -> `command.invoke` | Direct `0600` `control.sock` `service/describe` + `tools/call` with local `mcp-policy.toml` evaluation (default `allow`; fail-closed on malformed existing file) + on-disk `approvals/apr_*.json` when `prompt-user` is opted in; optional cold-start activation if installed-but-stopped unless `--no-start` ([`products/owo-control.md` §3b](../../../products/owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)) |
| `owo <service> --help` / `owo <service> <action> --help` | `abilities.get` (`include_offline: true`) -> generated flag/action help | Direct `0600` `control.sock` `service/describe`, else `0600` non-symlink offline cache `~/Library/Application Support/owo/cache/abilities/<service_id>.json` |
| `owo abilities [--service <id>] [--offline] [--json]` | `abilities.get` | Drop-in component manifest discovery (`owo-component.json` / `share/owo/components/`) + direct `0600` `control.sock` Service RPC v1 `service/describe` (+ offline cache with `--offline`) |
| `owo state get [--service <id>] [--key <k>] [--json]` | `state.get` (policy-gated `StateTable` read) | Direct `0600` `control.sock` status probe per discovered component when `owod` is absent |
| `owo state watch [--service <id>] [--key <k>] [--json]` | `state.watch` (immediate snapshot + live `state.delta` stream, incl. `removed: true` on `NOTE_EXIT`) | Plain-English diagnostic noting `owod` is required for cross-product live watch |
| `owo state query "<SQL>" [--json]` | `state.get` -> read-only SQL over an ephemeral `:memory:` SQLite projection materialized on demand (zero persistent DB / zero WAL `-shm` locking) | Materializes `:memory:` projection from direct `control.sock` status probes when `owod` is absent |
| `owo health [--service <id>] [--probe-live] [--json]` | `health.get` | Direct `0600` `control.sock` `ping` + `health` (`250 ms` probe timeout) |
| `owo run <service>.<command> [--args '<json>'] [--approval-token <apr_...>] [--timeout-ms <n>] [--json]` | `command.invoke` (explicit/scriptable alias for `owo <service> <action>`) | Direct `0600` `control.sock` `tools/call` with local `mcp-policy.toml` evaluation (default `allow`; fail-closed on malformed existing file) + on-disk `approvals/apr_*.json` when `prompt-user` is opted in |
| `owo update [--check] [<service>...] [--channel release\|homebrew\|dev] [--dry-run] [--yes] [--force] [--json]` | `update.check` / `update.apply` (orchestrates `update.prepare`, `update.drain`, `hub.draining`) | Direct Zone B2 `owo-fetch` + Zone B3 offline verifier + per-service `control.sock` drain fallback when `owod` is absent |
| `owo daemon install [--dry-run]` | Writes LaunchAgent plist (`__OWOD_BIN__` -> `libexec/owod`, `384` = `0o600`), `launchctl bootout` + `bootstrap gui/<uid>` | N/A |
| `owo daemon uninstall [--dry-run]` | `update.drain` + `launchctl bootout` + remove plist | N/A |
| `owo daemon status [--json]` | Connects to `owod.sock` (`hello` + `health.get`) | Reports `stopped` / `not_installed` (`exit 0` in `--json`) |
| `owo daemon restart` / `drain` | `update.drain` -> `launchd` respawns on next connect | `launchctl kickstart -k` if bootstrapped |

#### Normative Dual-Stack Fallback & Cold-Start Rules (Migration Safety)
1. **Probe order:** `owo` CLI and `owo mcp` resolve `owod.sock` per [`SPEC.md` §2.1](SPEC.md#21-deterministic-socket-path-sun_len--103-bytes) and attempt `connect_verified()` with a `250 ms` connect timeout.
2. **Clean fallback triggers:** Only `ENOENT`, `ECONNREFUSED`, or `UNAVAILABLE` (daemon draining) trigger fallback to direct per-service `control.sock` (Service RPC v1) and, if still offline, to cached `0600` `cache/abilities/<service_id>.json` (for `--help`) or optional cold-start activation of an installed-but-stopped daemon/app (for `owo <service> <action>` unless `--no-start` is passed).
3. **Never fall back on security errors:** `UNAUTHORIZED`, `PTY_ANCESTRY_DENIED`, `POLICY_DENIED`, `APPROVAL_REQUIRED`, `SECRET_REJECTED`, `PeerUidMismatch`, `SymlinkRefused`, or `InsecurePermissions` MUST fail closed immediately and MUST NEVER fall back to legacy sockets (preventing policy downgrade attacks).
4. **Wire cross-talk immunity:** Legacy NDJSON sockets begin with `{` (`0x7B`), which decodes as `>= 0x7B000000` (`> 2 GiB >> 262_144` B) on `owod.sock`'s `u32 BE` framing and is rejected before allocation (`FRAME_TOO_LARGE`).
5. **Version & protocol compatibility self-heal (`owo doctor` / `owo status`):** If `owo` CLI connects to `owod.sock` and detects `hello.daemon_version != env!("CARGO_PKG_VERSION")` (e.g. right after `brew upgrade owo`), it triggers `update.drain` (`{ target_version: env!("CARGO_PKG_VERSION"), deadline_ms: 2000 }`) and retries once so `launchd` activates the new `libexec/owod` binary seamlessly. For fleet-wide visibility, `owod` computes `protocol_compat` (`current | minor_behind | minor_ahead | legacy_v1 | incompatible | unknown`) and `transport` (`owod | legacy_control_sock | offline`) on every `FleetHealthEntry` (`health.get`) and `ProductAbilitiesRecord` (`abilities.get`) — combining live SemVer `2.0.0` handshakes, opt-in `allow_legacy_v1` bridged peers (`"1.0.0-legacy"`), and on-disk `component-manifest.schema.json` `protocol_version` / `min_protocol_version` fields for offline services.

---

## 5. Charter Compliance Audit (`CHARTER.md` Pillars 1, 2, 5, and 6)

Every requirement in this specification has been audited against [`CHARTER.md`](../../../CHARTER.md) with **zero violations**:

| Pillar | Charter Requirement | `owod` Architecture Compliance | Status |
|---|---|---|---|
| **Pillar 1 — Free & Open Source / Standalone-First** | Zero telemetry, zero phone-home, zero vendor lock-in, no mandatory resident daemon, every product runs standalone. | `owod` is strictly optional, Apache-2.0, zero-network, with `KeepAlive = false` (`0%` idle). Products boot, watch `~/.config/owo/*.toml` via local `kqueue`, serve direct `control.sock`, and verify on-disk `approvals/` when `owod` is absent. `owo mcp`, `owo ui`, and `owo` CLI fall back cleanly without `owod`. | **PASS (0 violations)** |
| **Pillar 2 — Security-Focused to a Fault (Fail Closed)** | Zone B1 zero network; `0700`/`0600` `AF_UNIX`; `getpeereid()` + `LOCAL_PEERTOKEN` + opt-in `LOCAL_PEERPID` PTY-ancestry; fail-closed integrity on malformed/tampered `mcp-policy.toml`; zero secrets over IPC (`RULE-036`); zero injection; atomic writes. | `owod` holds zero network entitlements (update fetches delegate strictly to explicit user-invoked Zone B2 `owo-fetch` + Zone B3 verifier). Mutual kernel peer auth + offline `Security.framework` Team ID + opt-in `PtyDescendant` blocking (`deny_pty_descendants = true`). `SockPathMode = 384` (`0o600`), `SUN_LEN <= 103` with `_CS_DARWIN_USER_TEMP_DIR` fallback. Control-plane-only boundary + secret scanner (`SECRET_REJECTED`) + redacted Control Console stream. Never falls back on security denials. | **PASS (0 violations)** |
| **Pillar 5 — Mandatory Per-Product MCP & 100% Agent-User Action Parity** | Every user capability invokable via MCP (`owo_<service>_<action>`); Start-Free Default (`allow`) with opt-in `mcp-policy.toml` (`read-only`, `prompt-user` 1-Click Micro-Approval Cards, `deny`). | `abilities.get` keeps `owo mcp` (`tools/list`), `owo <service> <action>` CLI dispatch + generated `--help`, `owo ui` (including Interactive Send autocomplete), and `owo abilities` driven by one live `AbilityManifest` source. `command.invoke` evaluates `mcp-policy.toml` (default `allow`) and stages parameter-bound, single-use Pillar 5 Micro-Approval Cards (`600 s` card TTL, `60 s` token TTL) when `prompt-user` is configured identically across MCP, CLI, and UI Interactive Send. | **PASS (0 violations)** |
| **Pillar 6 — UX First & "Just Works"** | Zero manual setup tax; self-healing first-run/upgrades; plain-English errors with 1-click recovery; effortless human controls. | `launchd` `Sockets` wakes `owod` in `< 5 ms` with zero manual daemon management; `O_DIRECTORY \| O_NOFOLLOW` + `fchmod(0o700)` auto-heals legacy permissions; `owo ui` attaches directly to warm `ui.sock` with `< 5 ms` theme fan-out and built-in Control Console; CLI auto-drains on `brew upgrade` version mismatch; `APPROVAL_REQUIRED` gives direct 1-click recovery to `owo ui approve`. | **PASS (0 violations)** |
