# OwO Control Protocol (`owo-ctl/v1`) — Normative Specification

**Status:** Normative (v1)  
**Transport:** `0600` `AF_UNIX` `SOCK_STREAM` (`owod.sock`)  
**Framing:** `u32 BE` length-prefixed UTF-8 JSON (`1..=262_144` bytes)  
**Schemas:** [`schemas/*.schema.json`](schemas/) (JSON Schema Draft 2020-12)  
**Conformance Vectors:** [`fixtures/valid-frames.json`](fixtures/valid-frames.json), [`fixtures/invalid-frames.json`](fixtures/invalid-frames.json)

---

## 1. Purpose & Charter Alignment

`owo-ctl/v2.0.0` (canonical directory `protocols/owo-ctl/v1/`) is the handrolled, zero-gRPC, zero-async-runtime bidirectional control protocol connecting all OwO products (`OwO Mux`, `OwO Speak`, `OwO Macros`, `OwO Print`, `OwO Maker`, `OwO Hardware` / `owo-hw-broker`, `OwO Harness`, `OwO Pixel`, `OwO Engine`, `OwO Room`) and CLI/UI/MCP callers to the optional `owod` hub daemon (`dev.constdecimalserrno.owod`).

- **Unified Standalone `control.sock` Wire Protocol (G7):** Standalone per-product `0600` `AF_UNIX` `control.sock` listeners migrate onto the exact same `owo-ctl/v2.0.0` `u32 BE` framing + SemVer `hello` handshake so Pillar 1 standalone fallback and `owod.sock` speak one wire protocol (see [`MIGRATION.md`](MIGRATION.md)).

Every implementation MUST uphold the Six Non-Negotiable Pillars in [`CHARTER.md`](../../../CHARTER.md):

- **Pillar 1 (Standalone-First):** `owod` is strictly optional. Every OwO product MUST boot, read `~/.config/owo/*.toml` directly (with local `kqueue` hot reload), and serve its standalone `control.sock` when `owod.sock` is absent, stopped, or unreachable. If evicted or disconnected, a product continues operating standalone and reconnects opportunistically with jittered exponential backoff (`250 ms`..`10 s`).
- **Pillar 2 (Fail-Closed, Zero-Network Zone B1):** `owod` holds zero network entitlements. Every connection undergoes mutual kernel peer authentication before reading byte 0. Every length, depth, schema, policy, and secret check fails closed.
- **Pillar 3 (Apple Silicon Performance):** Pure `kqueue`/`poll(2)` or split `std::os::unix::net::UnixStream` I/O — `0%` idle CPU and `0 MB` idle RAM via `launchd` socket activation.
- **Pillar 5 (100% Agent-User Action Parity & Opt-In Micro-Approvals):** Products advertise their live Ability Manifest (`commands[]`, `events[]`, `surfaces[]`) so `owo mcp` (`tools/list`), `owo <service> <action>` CLI dispatch + generated `--help`, `owo ui`, and `owo abilities` stay in lockstep. `command.invoke` calls are evaluated in one place by `~/.config/owo/mcp-policy.toml` (Start-Free Default: `allow` when absent; opt-in `read-only`, `prompt-user` single-use Micro-Approval tokens, or `deny`).
- **Pillar 6 (UX First):** Zero manual setup. Self-healing `0700` directory permissions and deterministic socket path discovery work out of the box.

---

## 2. Transport & Socket Path Resolution

### 2.1 Deterministic Socket Path (`SUN_LEN <= 103` Bytes)

Both `owod` and every client MUST resolve `owod.sock` in this exact order:

1. `$OWO_CTL_SOCK` — if set and non-empty (MUST reject NUL, bytes `< 0x20`, `..` path segments, or UTF-8 length `> 103` bytes).
2. `$OWO_RUNTIME_DIR/owod.sock` — defaulting to `~/Library/Application Support/owo/owod.sock`, used if its UTF-8 byte length is `<= 103`.
3. `<confstr(_CS_DARWIN_USER_TEMP_DIR)>/owo/owod.sock` — automatic macOS fallback when `$HOME` exceeds 61 bytes so `sockaddr_un.sun_path` never overflows macOS's `104`-byte (`103` + NUL) limit. Never fall back to world-writable `/tmp` or untrusted `$TMPDIR`.

### 2.2 Permissions & Binding Invariants

- **Parent directory:** Mode `0700`, owned by `geteuid()`, verified non-symlink via `O_DIRECTORY | O_NOFOLLOW` + `fstat()`. Legacy `0755` user-owned directories are auto-tightened via `fchmod(fd, 0o700)` (Pillar 6).
- **Socket file:** Mode `0600`, bound under an exclusive `flock(LOCK_EX | LOCK_NB)` on `.owod.lock` (`0600`) with `umask(0o077)` around `bind()` and post-bind `chmod(0o600)`.
- **Socket options:** Set `SO_NOSIGPIPE = 1` on every accepted and connected socket.

---

## 3. Wire Framing

Every message on `owod.sock` is a single length-prefixed UTF-8 JSON object:

```text
+--------------------+------------------------------------------+
| length: u32 BE     | payload: UTF-8 JSON (length bytes)       |
| (4 bytes, 1..=MAX) | (no trailing '\n', nesting depth <= 64)  |
+--------------------+------------------------------------------+
```

### 3.1 Normative Framing Rules (Fail-Closed)

1. **Length check before allocation:** Read exactly 4 bytes and decode `length` as unsigned 32-bit big-endian (`u32 BE`).
   - If `length == 0`: reject immediately with `INVALID_FRAME` and close the connection.
   - If `length > negotiated_max_frame_bytes` (default `262_144` bytes / `256 KiB` control-plane cap): reject immediately with `FRAME_TOO_LARGE` **before allocating** the payload buffer, and close the connection.
2. **Dual-stack cross-talk immunity:** Legacy NDJSON sockets begin with `{` (`0x7B`), which as a `u32 BE` prefix decodes to `>= 0x7B000000` (`> 2 GiB >> 262_144`). Any accidental NDJSON write to `owod.sock` is rejected instantaneously before allocation.
3. **Exact read & UTF-8 validation:** Read exactly `length` bytes (`EOF` mid-frame is `INVALID_FRAME`), verify valid UTF-8 (`INVALID_UTF8`), and verify JSON nesting depth `<= 64` using an iterative O(n) `{`/`[` scanner (`JSON_DEPTH_EXCEEDED`) **before** invoking the JSON parser.
4. **Strict JSON object:** Every frame payload MUST be a JSON object conforming to [`schemas/envelope.schema.json`](schemas/envelope.schema.json). Trailing bytes after the JSON root object are forbidden.

---

## 4. Peer Authentication & Trust Boundaries

Before reading byte 0 on `accept()` (and immediately after `connect()` on the client), both peers execute fail-closed kernel authentication:

1. **Same-UID check:** `getpeereid(fd)` MUST succeed and satisfy `peer_euid == geteuid()`.
2. **Mandatory `LOCAL_PEERTOKEN`:** Retrieve the 32-byte Mach `audit_token_t` (`[u32; 8]`). Reject all-zero tokens and `INVALID_AUDIT_TOKEN` (`[u32::MAX; 8]`). Decode via `libbsm` (`audit_token_to_euid`, `audit_token_to_egid`, `audit_token_to_pid`, `audit_token_to_pidversion`) and cross-check `euid` against `getpeereid()` and `pid` against `LOCAL_PEERPID`.
3. **PID-reuse immunity:** Bind the connection's identity to `(pid, pidversion, audit_token)` for its entire lifetime. Never trust a client-claimed `pid` over the kernel-attested `audit_token`.
4. **Offline Code-Signature Verification (`Security.framework`):** Verify the peer via `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)` + `SecCodeCheckValidity(kSecCSNoNetworkAccess)` + `SecCodeCopySigningInformation` (30 s TTL / 64-entry cache keyed by full 32-byte `audit_token_t`):
   - **Release builds:** `role = "product"` registrations and privileged hub mutations MUST match the OwO Developer ID Team ID. Validly signed same-UID CLI/MCP clients are permitted for `role = "client"` (governed by `mcp-policy.toml`).
   - **Ad-hoc dev builds:** Require a valid signature and non-empty `kSecCodeInfoIdentifier`.
5. **PTY-Ancestry & `CallerOrigin`:** `owod` tracks registered `OwO Mux` PIDs and walks `PROC_PIDTBSDINFO` (`64`-hop cap) on each connection to tag `CallerOrigin`: `Product(service_id)`, `HumanUi`, `LocalCli`, `AgentMcp`, or `PtyDescendant`. `PtyDescendant` callers are rejected with `PTY_ANCESTRY_DENIED` only when `deny_pty_descendants = true` is opted into in `mcp-policy.toml` (default: `false`).
6. **Zero Secrets Over `owod.sock` (`RULE-036`):** Config/event/command payloads are scanned for secret patterns before routing; matches fail closed with `SECRET_REJECTED` without echoing the secret.

---

## 5. Multiplexed Bidirectional Envelopes

One persistent `AF_UNIX` connection carries full-duplex multiplexed traffic using 5 tagged JSON envelopes ([`schemas/envelope.schema.json`](schemas/envelope.schema.json)):

| `type` | Direction | Required Fields | Purpose |
|---|---|---|---|
| `req` | Either | `type`, `id`, `method`, `params` | Request expecting a correlated `res` |
| `res` | Either | `type`, `id`, `ok`, (`result` or `error`) | Response correlated by `id` |
| `notify` | Either | `type`, `method`, `params` (optional `seq`, `ts_ms`) | One-way push notification (no `id`, no response) |
| `ping` | Either | `type`, `ts_ms` | Liveness probe |
| `pong` | Either | `type`, `ts_ms` | Echo of `ping.ts_ms` |

### 5.1 Request ID Parity

To eliminate ID collisions on full-duplex streams:
- **Client-initiated `req.id`:** Odd positive integers (`1, 3, 5, ...`).
- **Daemon-initiated (`owod`) `req.id`:** Even positive integers (`2, 4, 6, ...`).

`id` MUST be `>= 1` (`u64`). `notify`, `ping`, and `pong` MUST NOT carry an `id` field.

### 5.2 Error Object ([`schemas/error.schema.json`](schemas/error.schema.json))

Failed responses (`"ok": false`) carry an `error` object:

```json
{
  "code": "APPROVAL_REQUIRED",
  "message": "Action requires human confirmation via Micro-Approval Card.",
  "retryable": false,
  "approval_id": "apr_9f2a4c8e1b0d7f3a",
  "data": { "ui_surface": "approve", "expires_at_secs": 600, "high_risk": true }
}
```

---

## 6. Core Message Catalog

All payloads are normatively defined by Draft 2020-12 JSON Schemas under [`schemas/`](schemas/).

### 6.1 Handshake, SemVer 2.0.0 Negotiation & Registration ([`hello.schema.json`](schemas/hello.schema.json))

1. **`hello` (`req`/`res`, Client -> `owod`, mandatory frame #1 within `2 s` `HANDSHAKE_TIMEOUT`):**
   - **Strict SemVer 2.0.0 wire versions:** `protocol_version`, `min_protocol_version`, `negotiated_protocol_version`, `server_protocol_version`, and `server_min_protocol_version` MUST be strict `MAJOR.MINOR.PATCH` strings matching `^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$` (no leading zeros, no pre-release/build suffixes, `u16` components). Current canonical wire version: `2.0.0` (`MIN_PROTOCOL_VERSION = 2.0.0`).
   - **Negotiation & fail-closed rejection:**
     - If `client.major != server.major`, OR `min(client.protocol_version, server.protocol_version) < max(client.min_protocol_version, server.min_protocol_version)`: fail closed with `UNSUPPORTED_VERSION`, attach structured `error.data` (`{ "server_version", "server_min_version", "client_version", "upgrade_cmd" }`), and close the socket immediately.
     - Otherwise `negotiated_protocol_version = min(client.protocol_version, server.protocol_version)` and `protocol_compat` is classified as:
       - `current`: `client.major == server.major && client.minor == server.minor`
       - `minor_behind`: `client.major == server.major && client.minor < server.minor` (within `server_min_protocol_version`)
       - `minor_ahead`: `client.major == server.major && client.minor > server.minor` (within `client.min_protocol_version`)
   - **1-Release `legacy_v1` Dual-Accept Bridge (`allow_legacy_v1`):** When `owod` is configured with `allow_legacy_v1 = true` during the 1-release migration window, a legacy integer `protocol_version: 1` (`min_version: 1`) `hello` is accepted, replied to with a v1-compatible `HelloResult` (`negotiated_version: 1`), and tagged in fleet tables as `protocol_version: "1.0.0-legacy"`, `protocol_compat: "legacy_v1"`. When `allow_legacy_v1 = false` (default), integer `protocol_version: 1` fails closed with `UNSUPPORTED_VERSION` and structured `error.data`. Non-`1` integers or mixed string/integer version fields always fail closed.
   - **Forward-compatible minor evolution:** Evolving metadata/result payloads (`HelloParams`, `HelloResult`, `RegisterParams`, `AbilityManifest`, `CommandSpec`, `FleetHealthEntry`, `HealthGetResult`, `ProductAbilitiesRecord`) tolerate unknown optional fields from newer minor peers (e.g. `2.1.0`). Security-critical outer envelopes and auth payloads (`Envelope`, `ErrorObject`, `CommandInvokeParams`) strictly reject unknown fields (`additionalProperties: false` / `#[serde(deny_unknown_fields)]`).
   - Negotiates `max_frame_bytes = min(client.max_frame_bytes, 262_144)`.
   - Declares `role` (`"product"` | `"client"`), `client` metadata (`service_id?`, `version`, `pid`, `instance_id`), optional `spec_version`, and `capabilities[]` (including standard peer capability `"lifecycle"` when the product implements `lifecycle.close_windows` and `lifecycle.quit`).
   - `owod` replies with `negotiated_protocol_version`, `server_protocol_version`, `server_min_protocol_version`, optional `protocol_compat`, `daemon_version`, `session_id`, `max_frame_bytes`, `ping_interval_ms`, `idle_timeout_ms`, `capabilities[]` (`"registry"`, `"state"`, `"config.get"`, `"config.set"`, `"config.fanout"`, `"theme.fanout"`, `"updates"`, `"events"`, `"jobs"`, `"ui"`, `"components"`, `"approvals"`), and authoritative `snapshot` (`theme_preset`, `config_rev`) so reconnecting peers resync immediately.
   - Any non-`hello` frame before handshake completes fails with `HANDSHAKE_REQUIRED`.

#### Fleet Protocol Compatibility Matrix (`owo doctor` / `owo status`)

| Condition (vs `owod` `server_protocol_version` / `server_min_protocol_version`) | `protocol_compat` | `transport` | `owo doctor` / `owo status` Guidance |
|---|---|---|---|
| Same `MAJOR.MINOR` (online or offline manifest) | `current` | `owod` \| `offline` | Healthy / current |
| Same `MAJOR`, `peer.minor < server.minor`, `peer >= server_min` | `minor_behind` | `owod` \| `offline` | Compatible; recommend `owo update` |
| Same `MAJOR`, `peer.minor > server.minor`, `server >= peer_min` | `minor_ahead` | `owod` \| `offline` | Compatible; `owod` behind peer minor |
| Connected via `allow_legacy_v1 = true` integer `1` bridge (`"1.0.0-legacy"`) | `legacy_v1` | `owod` \| `legacy_control_sock` | Deprecated 1-release bridge; upgrade product |
| `MAJOR` mismatch or `< min_protocol_version` | `incompatible` | `owod` \| `offline` | Action required: fail-closed handshake / `owo update` |
| Offline manifest or legacy socket lacks `protocol_version` | `unknown` | `legacy_control_sock` \| `offline` | Unknown protocol version |
2. **`register` (`req`/`res`, Product -> `owod`):**
   - Registers (or updates) a connected product's `service_id` (`^[a-z0-9][a-z0-9_-]{0,31}$`), `version`, `pid`, `capabilities[]`, optional `direct_socket_path` (Pillar 1 standalone fallback), and full **Ability Manifest**:
     - `commands[]`: `{ name, description, input_schema, output_schema, risk_tier, requires_approval, async_job?, idempotent?, deprecated?, since_version? }` (Draft 2020-12 schemas; `risk_tier` in `read_only | write | privileged | physical`; `requires_approval` is advisory UI metadata only and does not override `mcp-policy.toml`; `async_job: true` indicates the command returns a `job_id` immediately and streams `<service_id>.job.progress`).
     - `events[]`: `{ topic, description, payload_schema? }` — open-world `eventTopic` matching `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*){1,3}$` with strict namespace ownership (product `X` may only declare and emit `X.*` topics; hub reserves `ctl.*`, `registry.*`, `config.*`).
     - `surfaces[]`: `{ surface, path?, title, description, route_params? }` (`owo ui <surface>[/<path>]`) — open-world `surface` matching `^[a-z0-9][a-z0-9_-]{0,31}$`, validated against `{built-ins: config, install, approve} ∪ {verified registered component surfaces}` (from verified drop-in component manifests or live `register`).

### 6.2 Live Ability Discovery ([`abilities.schema.json`](schemas/abilities.schema.json))

- **`abilities.get` (`req`/`res`, Caller -> `owod` or `owod` -> Product):**
  - `params`: `{ service_id?: string, include_offline?: bool }`.
  - Returns live Ability Manifests for one or all connected products (plus cached `0600` manifests for installed-but-stopped products when `include_offline: true`).
  - Each `CommandSpec`'s `input_schema` (Draft 2020-12) and `description` normatively drive **both** **`owo mcp`** (`tools/list`, mapping `<service_id>.<action>` -> `owo_<service_id>_<action>`) **and** the One-CLI **`owo <service> <action> [--flag val]`** dynamic dispatcher + generated `owo <service> --help` / `owo <service> <action> --help` (as well as `owo ui` Interactive Send autocomplete and `owo abilities`).

### 6.3 Unified Command Dispatch ([`command.schema.json`](schemas/command.schema.json))

- **`command.invoke` (`req`/`res`, Caller -> `owod` -> Target Product):**
  - `params`: `{ command, arguments, timeout_ms?, approval_token? }` where `command` is namespaced `<service_id>.<action>` (e.g. `mux.open_session`, `speak.start_dictation`, `print.status`, `mux.health`, `speak.version`).
  - Unified dispatch target for **`owo mcp`** (`tools/call`), **`owo <service> <action> [--flag val]`** (CLI flags deterministically coerced from `CommandSpec.input_schema` per [`products/owo-control.md` §3b](../../../products/owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)), **`owo run <service>.<action> --args '<json>'`** (explicit JSON alias), and **`owo ui`** Interactive Send.
  - `owod` evaluates `~/.config/owo/mcp-policy.toml` (default `allow` when absent; auto-heals same-UID, non-symlink regular `0644` / group-or-world-readable mode drift via `chmod 0600` with a warning log; fails closed to `deny` on symlink `O_NOFOLLOW`, foreign-UID, non-regular file, group/world-writable `mode & 0o022 != 0`, or corrupt/invalid TOML) and opt-in `deny_pty_descendants` rules before forwarding to the owning product.
  - If policy resolves to `prompt-user` and no valid single-use `approval_token` (`apr_<16..64 hex>`) is supplied, `owod` stages a Pillar 5 Micro-Approval Card (`600 s` TTL, bound to `command + sha256(canonical_arguments) + caller_audit_token_hash`) and returns `ok: false` with `code: "APPROVAL_REQUIRED"` and `approval_id`.
  - Once approved in `owo ui approve`, `owod` mints a single-use `60 s` `approval_token` consumed once by the target product. (In Pillar 1 standalone mode without `owod`, products fall back to on-disk `approvals/apr_*.json` verification.)

### 6.4 Health ([`health.schema.json`](schemas/health.schema.json))

- **`health.report` (`notify`, Product -> `owod`):** Pushed on state transitions and on the `15 s` heartbeat: `service_id`, `status` (`starting | healthy | degraded | error | stopping`), `version`, `uptime_secs`, `subsystems[]`, optional `heartbeat_age_ms`, `ui_hang_count`, `last_error`.
- **`health.get` (`req`/`res`, Caller -> `owod`):** Optional `service_id` filter and `probe_live` boolean (`250 ms` live probe). Returns `owod` health (`daemon_status`, `daemon_uptime_secs`, `daemon_version`, `daemon_protocol_version`, `daemon_min_protocol_version`) plus per-service status (`FleetHealthEntry`, including synthesized `offline` for installed-but-disconnected products, plus `protocol_version`, `negotiated_protocol_version`, `transport`, and `protocol_compat`).

### 6.5 Live Theme, Policy-Gated `config.get` & Config Fan-Out ([`theme-config.schema.json`](schemas/theme-config.schema.json))

- **Open-world `configFile` namespace:** `configFile` matches `^[a-z0-9][a-z0-9_-]{0,31}\.toml$`. `owo.toml` and `mcp-policy.toml` are hub built-ins; any `<service_id>.toml` overlay is validated dynamically against the owning component's signed `config_schema_path` (zero hardcoded central file enum).
- **`theme.set` (`req`/`res` Caller -> `owod`, `notify` `owod` -> All Products):** Validates `preset` against the 9 canonical presets in `themes/themes.json`, atomically writes `~/.config/owo/owo.toml`, increments `generation`, and fans out `{ preset, follow_system?, accent_hex?, generation, blake3? }` to all connected products.
- **`config.get` (`req`/`res`, Caller -> `owod`):** Policy-gated read of a non-secret `~/.config/owo/<configFile>` (`{ file }`) returning `{ file, generation, blake3, config }` (`RULE-036`-scanned; `mcp-policy.toml` + `CallerOrigin` enforced before returning data). Under Pillar 1 standalone fallback when `owod` is absent, callers read via `owo-config-core` + direct `control.sock`.
- **`config.set` (`req`/`res`, Caller -> `owod`, G1):** Policy-gated, schema-validated write (`{ file, patch | config, dry_run?, approval_token? }`, mutually exclusive `patch` vs `config`). Validated against the component's signed `config_schema_path`, `RULE-036`-scanned (`SECRET_REJECTED`), gated by `mcp-policy.toml`, atomically written via `owo-config-core` (unless `dry_run: true`), and fanned out via `config.<service_id>.changed`.
- **`config.validate` (`req`/`res`, Caller -> `owod`, G1):** Read-only schema + `RULE-036` validation (`{ file, config }`) returning `{ file, valid, errors[] }` without touching disk.
- **`config.changed` / `config.<service_id>.changed` (`notify`, `owod` -> Subscribed Products/Callers):** Emitted by `owod`'s `kqueue` watcher (`2 ms` debounce) with `{ file, generation, blake3, changed_keys[] }`. Per-service `config.<service_id>.changed` notifications allow products and callers to subscribe strictly to a single component's overlay without receiving unrelated config churn (with Pillar 1 fallback to local `owo-config-core` `kqueue` watching + direct `control.sock` when `owod` is absent). Products compare `(file, blake3)` against their local Last-Known-Good hash to avoid redundant reloads.

### 6.6 Centralized Updates & Graceful Drain ([`update.schema.json`](schemas/update.schema.json))

- **`update.status` (`req`/`res`, Caller -> `owod`):** Strictly zero-network Zone B1 read of fleet versions, last explicit check metadata (`source: "owo-fetch" | "homebrew" | "none"`), and per-service `readiness` (`ready | busy | draining` + optional `busy_reason`).
- **`update.check` (`req`/`res`, Caller -> `owod`):** Aggregates live registered versions from every connected product (`register`/`health`) plus installed-but-stopped binaries on disk, compares against the configured `channel` (`release | homebrew | dev` [optional local `.play-kit` manifest]), and returns per-service `diffs[]` (`{ service_id, current_version, target_version, channel, sha256, requires_restart, blocked_reason? }`) alongside `components[]`. `mode: "cached"` is pure Zone B1; `mode: "explicit_user"` delegates to one-shot Zone B2 `owo-fetch` + Zone B3 offline verifier only on explicit human action (never scheduled in background).
- **`update.readiness` (`notify`, Product -> `owod`):** Reports transitions between `ready`, `busy` (e.g. `"active_print_job"`, `"active_dictation"`), and `draining`.
- **`update.prepare` (`req`/`res`, `owod` -> Product):** Asks a running product `{ target_version, force? }` if it is safe to update right now. Product replies `{ ready: true }` or `{ ready: false, busy_reason: "active_print_job" | "active_dictation" | ..., retry_after_ms }`; `owod` MUST NOT drain or kill a busy product unless `force: true`.
- **`update.drain` (`req`/`res`, `owod` -> Product):** Instructs a product `{ target_version, deadline_ms, force? }` (with legacy alias `timeout_ms`) to flush state cleanly (e.g. `OwO Mux` saves `sessions.json`, `OwO Speak` commits current utterance, closes sockets) and exit cleanly within `deadline_ms` (`500..=60_000` ms) so `owod` can atomically swap the binary/`.app`.
- **`update.apply` (`req`/`res`, Caller -> `owod`):** Centralized fleet update orchestrator `{ components?, channel?, force?, dry_run?, confirmed?, approval_token? }`. Enforces:
  1. **Policy gate:** Governed by `~/.config/owo/mcp-policy.toml` (executes directly under default `allow`; when opted into `prompt-user`, requires CLI interactive/`--yes` (`confirmed: true`) or a single-use 1-click Micro-Approval Card (`approval_token: "apr_..."`), otherwise returning `APPROVAL_REQUIRED` with `approval_id`).
  2. **Verify-before-touch:** Downloads (via Zone B2 `owo-fetch`) and verifies SHA-256 + macOS code signature/notarization (or signed local `dev` `.play-kit` manifest) in Zone B3 **before** draining any running app.
  3. **Atomic swap + health verify + automatic rollback:** Swaps binary/`.app` atomically, relaunches target, waits for reconnect on `owod.sock` reporting `target_version` + `healthy`; automatically rolls back to the previous backup if health verification fails or times out.
  4. **Deterministic ordering:** Updates leaf products first (`speak`, `macros`, `print`, `maker`, `harness`, `hardware`, `pixel`, `engine`, `room`), then `mux`, and updates `owod` itself **last** via `hub.draining` + `launchd` bound-FD handoff.
- **`hub.draining` (`notify`, `owod` -> All Connected Products):** Broadcast by `owod` before self-update or daemon drain (`{ target_version, reason, deadline_ms, reconnect_after_ms, handoff_mode }`) so connected products pause new RPCs and reconnect after `reconnect_after_ms` jitter across the `launchd` bound-FD handoff (`OWOD.md` §2.6 & §3.4).

### 6.7 Lightweight Event Pub/Sub & Open-World Namespace Ownership ([`event.schema.json`](schemas/event.schema.json))

- **Open-world `eventTopic` & strict namespace ownership:** Every topic matches `^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*){1,3}$` (or prefix wildcard `<prefix>.*` on subscribe). Product `X` may ONLY emit `X.*` topics declared in its `register.abilities.events[]` (cross-namespace emits fail closed with `UNAUTHORIZED`). The hub reserves `ctl.*`, `registry.*` (e.g. `registry.changed` on drop-in manifest or live registration changes), and `config.*` (e.g. `config.<service_id>.changed`).
- **`event.subscribe` / `event.unsubscribe` (`req`/`res`):** Subscribe/unsubscribe to open-world dot-delimited topic patterns (e.g. `speak.*`, `mux.session.attention`, `print.job.state`, `registry.changed`, `config.<service_id>.changed`, `ctl.evicted`). **`event.subscribe` is explicitly policy-gated** through `~/.config/owo/mcp-policy.toml` + `CallerOrigin` (unpoliced subscriptions are forbidden; disallowed topics fail closed with `POLICY_DENIED`). Both methods share `eventSubscribeParams` and return `eventSubscribeResult` (`{ subscribed: [...] }` with the caller's remaining active topics).
- **`event.emit` (`notify`, Product -> `owod` -> Subscribers):** Metadata-only event payload **`<= 4_096` bytes** (`4 KiB`), `RULE-036`-scanned (`SECRET_REJECTED`). Zero raw transcripts, zero PTY text, zero secrets.
- **`event.lagged` (`notify`, `owod` -> Subscriber):** Emitted when a subscriber's bounded queue drops coalesced/oldest events (`{ dropped_count, next_seq }`).

### 6.8 Retained Live `StateTable` (`state.publish`, `state.get`, `state.watch`, `state.delta`)

`owod` maintains an authoritative in-memory **`StateTable`** (`OWOD.md` §3.1) providing a brokered logical state view across physically isolated per-product runtimes — zero shared disk database:

- **`state.publish` (`req`/`res` or `notify`, Product -> `owod`):** Publishes `{ service_id, key, summary_state?, payload }` where `service_id` MUST match the caller's kernel-authenticated registered `service_id` (strict namespace ownership), `payload` is metadata-only **`<= 4_096` bytes** (`4 KiB`), and `RULE-036`-scanned (`SECRET_REJECTED` on any secret match). Latest-wins per `(service_id, key)`. All entries for a `service_id` are **auto-cleared** on disconnect or `EVFILT_PROC` `NOTE_EXIT`.
- **Standardized 6-state `summary_state`:** Optional enum `idle | thinking | working | happy | alert | sleeping`, powering live status badges in the One Master UI Shell sidebar (`owo ui`) and `OwO Mux` / `OwO Hardware` indicators.
- **`state.get` (`req`/`res`, Caller -> `owod`):** Policy-gated (`~/.config/owo/mcp-policy.toml` + `CallerOrigin`) read with optional `{ service_id?, key? }` filter, returning the current retained `StateTable` entries visible to the caller.
- **`state.watch` (`req`/`res`, Caller -> `owod`) & `state.delta` (`notify`, `owod` -> Watcher):** Policy-gated (`~/.config/owo/mcp-policy.toml` + `CallerOrigin`) subscription with optional `{ service_id?, key? }` filter. `owod` returns an **immediate snapshot** of matching retained entries on subscribe, followed by live **`state.delta`** notifications on every update or eviction (including `{ service_id, key, removed: true }` when cleared on disconnect or `EVFILT_PROC` `NOTE_EXIT`).

### 6.9 Async Jobs & Cancellation (`job.status`, `job.cancel`, `<service_id>.job.progress`) ([`job.schema.json`](schemas/job.schema.json))

Long-running commands (`CommandSpec.async_job: true`, exceeding `command.invoke`'s `30_000 ms` cap) return a `job_id` immediately and use the normative `job.*` protocol:
- **`job.status` (`req`/`res`, Caller -> `owod` -> Product):** `{ service_id, job_id }` returning `{ service_id, job_id, state, progress_pct?, detail?, result_ref?, error?, updated_at_unix_ms? }` where `state` is `queued | running | succeeded | failed | cancelled` and `result_ref` is a typed [`ArtifactRef`](schemas/artifact.schema.json).
- **`job.cancel` (`req`/`res`, Caller -> `owod` -> Product):** `{ service_id, job_id }` returning `{ service_id, job_id, cancelled, state }`.
- **`<service_id>.job.progress` (`notify`, Product -> `owod` -> Subscribers):** Reserved per-service progress stream (`{ job_id, state, progress_pct? (0..=100), detail?, result_ref?, error? }`).

### 6.10 Hub-Level UI Deep-Link, Close & Active Surface (`ui.open`, `ui.close`, `ui.active_surface`) ([`ui.schema.json`](schemas/ui.schema.json))

- **`ui.open` (`req`/`res`, Caller -> `owod`):** `{ surface, path?, query? }` validated against open-world registered surfaces and routed uniformly by `owod` to `OwO Mux` `WKWebView` (`mode: "mux_webview"`) or ephemeral loopback browser (`mode: "loopback_browser"`).
- **`ui.close` (`req`/`res`, Caller -> `owod`):** `{ surface?, all? }` closing a specific UI surface (`surface` set, `all` omitted or `false`) or all open UI surfaces (`all: true`, `surface` omitted) and returning `{ closed_count }` (`integer >= 0`). Empty (`{}` or `{ all: false }`) and conflicting (`{ surface, all: true }`) invocations MUST fail closed with `INVALID_PARAMS`. `owod` routes `ui.close` to connected peers advertising capability `"lifecycle"` via `lifecycle.close_windows` (and closes any hub-managed loopback surfaces).
- **`ui.active_surface` (`req`/`res`, Caller -> `owod`):** Read-only query returning `{ active, surface?, path?, query?, mode? }` for the currently focused UI surface.

### 6.11 Component Lifecycle & Standard Peer Lifecycle Hooks ([`component.schema.json`](schemas/component.schema.json), [`lifecycle.schema.json`](schemas/lifecycle.schema.json))

Backed by verified drop-in `component-manifest.schema.json` `cold_start` metadata and gated by `mcp-policy.toml`:
- **`component.list` (`req`/`res`, Caller -> `owod`):** `{ include_stopped? }` returning discovered components (`service_id`, `display_name`, `state`, `version?`, `pid?`, `cold_start_supported`, `manifest_path?`).
- **`component.start` / `component.stop` / `component.restart` (`req`/`res`, Caller -> `owod`):** `{ service_id, timeout_ms? (500..=60_000), force?, approval_token? }` returning `{ service_id, state, pid?, previous_state? }`.
- **Standard Peer Capability `"lifecycle"` (`owod` -> Product):** Products advertising `"lifecycle"` in `hello.capabilities[]` / `register.capabilities[]` MUST implement two standard peer hooks ([`lifecycle.schema.json`](schemas/lifecycle.schema.json)):
  - **`lifecycle.close_windows` (`req`/`res`, `owod` -> Product):** `{ surface?, all? }` (same non-empty, non-conflicting validation as `ui.close`) -> `{ closed_count, hidden? }`. Closes or hides product UI windows, `WKWebView` panels, or HUD overlays without terminating the process.
  - **`lifecycle.quit` (`req`/`res`, `owod` -> Product):** `{ reason?, deadline_ms? (500..=60_000) }` -> `{ accepted: true, exiting: true }`. **Normative ACK-before-exit contract:** the peer MUST encode and flush the `res` frame (`{ accepted: true, exiting: true }`) onto the socket **before** initiating subsystem teardown, closing listeners, or exiting the process so `owod` never observes a premature `EOF` or broken pipe on graceful stop/restart.
- **Normative `owod`-Supervised Execution Semantics (`component.{start,stop,restart}`):**
  - **LaunchAgent daemons:** `component.restart` uses `launchctl kickstart -k` on the component's LaunchAgent domain target. LaunchAgent plists MUST preserve `KeepAlive=false` socket-activation semantics so `lifecycle.quit` / `component.stop` exits cleanly without unlinking launchd-managed sockets or triggering crash-loop respawn.
  - **`.app` bundles:** `component.stop` / `component.restart` sends `lifecycle.quit` (falling back to `SIGTERM` if the peer does not exit within `deadline_ms` / `timeout_ms` or does not advertise `"lifecycle"`), observes process termination via `kqueue` `EVFILT_PROC` `NOTE_EXIT` (never polling `kill(pid, 0)`), and for `component.start` / `component.restart` relaunches in the background via `open -g -a <BundlePath>`.

### 6.12 Approval Lifecycle Introspection (`approval.status`, `approval.cancel`) ([`approval.schema.json`](schemas/approval.schema.json))

- **`approval.status` (`req`/`res`, Caller -> `owod`):** `{ approval_id }` returning `{ approval_id, state (pending | approved | denied | expired | cancelled), command?, expires_at_unix_ms?, approval_token? }`.
- **`approval.cancel` (`req`/`res`, Caller -> `owod`):** `{ approval_id }` cancelling a pending card and returning `{ approval_id, cancelled, state }`.
- **Mandatory `audit_token_hash` Peer-Scoping:** Both RPCs MUST verify via constant-time comparison that the caller's kernel-attested `audit_token_hash` matches the originating peer that triggered `APPROVAL_REQUIRED`. Cross-peer polling or cancellation MUST fail closed with `POLICY_DENIED`; `approval_token` is released ONLY to the originating peer when `state == "approved"`.

---

## 7. Control Plane vs Data Plane Boundary (Normative)

`owod.sock` is **strictly a control plane**. Bulk, streaming, or sensitive data MUST stay on product-local data planes and MUST NEVER traverse `owod.sock`:

| Data Class | Allowed on `owod.sock`? | Authoritative Data Plane | Control-Plane Reference |
|---|---|---|---|
| Registration, Ability Manifests, health, theme, config hash / `config.get`, update inventory, retained `StateTable` (`state.*`), lightweight events | **YES** (`<= 256 KiB` cap; events & `state.publish` payloads `<= 4 KiB`) | `owod.sock` | Inline JSON |
| `command.invoke` arguments & bounded JSON results | **YES** (`<= 256 KiB`) | `owod.sock` (or direct `control.sock` fallback) | Inline JSON |
| `OwO Mux` PTY byte streams, scrollback, screenshots | **NO** | `owo-mux` PTYs / `0600` cache files | `session_id`, status, or validated path |
| `OwO Speak` raw audio PCM (`16 kHz f32`) | **NO** | `xpc_shmem` dual-channel SPSC ring | Never referenced |
| `OwO Speak` decrypted transcripts & `.owoe` vaults | **NO** | `~/Library/Application Support/owo/speak/*.owoe` | Opaque `record_id` only |
| `OwO Print` camera JPEG frames, `.3mf`, `.stl`, G-code | **NO** | `owo-printd` worker ring & `0700` dirs | Opaque `snapshot_id` / validated path |
| `OwO Maker` CAD/STEP/GLB/KiCad blobs | **NO** | Local workspace & `0700` artifact dirs | Typed [`ArtifactRef`](schemas/artifact.schema.json) (`artifact_id`, validated `path`, `mime_type`, `byte_len`, `sha256`) |
| `OwO Pixel` PNG/GIF/`.opix` sprites & `OwO Engine` `.lpak`/mesh exports | **NO** | Local workspace & `0700` cache dirs (`0600` files) | Typed [`ArtifactRef`](schemas/artifact.schema.json) (`<= 256 KiB` metadata only; `LOCKED_BY_HUMAN` on human pointer takeover) |
| `OwO Room` P2P WebRTC media/screen-share streams | **NO** | Ephemeral P2P DTLS/SRTP session | Room metadata / admission state only |
| `OwO Hardware` AMOLED pixel buffers, `.uf2`/firmware & viewer screenshots | **NO** | `owo-hw-broker` USB CDC / Zone B3 staging / `0700` `~/Library/Caches/owo/hardware/viewer-screenshots/` (`0600` PNGs) | Asset ID / verified digest / validated cache path only (zero base64 blobs over `owod.sock` or `ui_http.rs` `64 KiB` cap) |
| `owo ui` HTML/CSS/JS/WOFF2 assets | **NO** | `owo-ui://` (`AF_UNIX`) or loopback `127.0.0.1` | Surface route `<surface>/<path>` |
| Secrets, API keys, Keychain keys, SSH keys, printer Access Codes (`RULE-036`) | **NEVER** | macOS Keychain / Secure Enclave | Forbidden (`SECRET_REJECTED`) |

---

## 8. Limits, Backpressure & Slow-Consumer Eviction

| Constant | Default / Cap | Behavior on Violation |
|---|---|---|
| `MAX_SUN_PATH_BYTES` | `103` B | Fall back to `_CS_DARWIN_USER_TEMP_DIR`, else fail closed |
| `MAX_FRAME_BYTES` | `262_144` B (`256 KiB`) | Reject before allocation (`FRAME_TOO_LARGE`) + close |
| `MAX_EVENT_PAYLOAD_BYTES` / `MAX_STATE_PAYLOAD_BYTES` | `4_096` B (`4 KiB`) | Reject (`FRAME_TOO_LARGE`) |
| `MAX_JSON_DEPTH` | `64` | Reject before JSON parse (`JSON_DEPTH_EXCEEDED`) + close |
| `HANDSHAKE_TIMEOUT` | `2 s` | Close socket if `hello` not received |
| `WRITE_TIMEOUT` | `2 s` | Evict slow consumer |
| `PING_INTERVAL` / `LIVENESS_TIMEOUT` | `15 s` / `45 s` | Close after 3 missed pongs |
| `MAX_INFLIGHT_REQUESTS` | `32` per direction | Return `TOO_MANY_INFLIGHT` |
| `MAX_CONNECTIONS` | `64` (+`4` reserved health slots) | Reject excess with `UNAVAILABLE` |
| Outbound queue: control lane | `32` frames (`req`/`res`/`ping`/`pong`) | Evict peer on overflow |
| Outbound queue: event lane | `64` frames (`notify`) | Latest-wins coalescing for `theme.set`, `config.changed`, and `state.delta` (per `(service_id, key)`); on non-coalescable overflow, best-effort `ctl.evicted` (`reason: "slow_consumer"`) + `shutdown(SHUT_RDWR)` + close |
| Rate limits (per peer) | `60 req/s` (burst `120`), `5 approval cards/min` (`64` global pending max) | Return `RATE_LIMITED` |

---

## 9. Stable Error Codes

All error codes are defined in [`schemas/error.schema.json`](schemas/error.schema.json):

`INVALID_FRAME`, `FRAME_TOO_LARGE`, `JSON_DEPTH_EXCEEDED`, `INVALID_UTF8`, `HANDSHAKE_REQUIRED`, `UNSUPPORTED_VERSION`, `METHOD_NOT_FOUND`, `INVALID_PARAMS`, `UNAUTHORIZED`, `PTY_ANCESTRY_DENIED`, `POLICY_DENIED`, `APPROVAL_REQUIRED`, `SECRET_REJECTED`, `RATE_LIMITED`, `TOO_MANY_INFLIGHT`, `SLOW_CONSUMER`, `TIMEOUT`, `UNAVAILABLE`, `CONFLICT`, `LOCKED_BY_HUMAN`, `INTERNAL_ERROR`.

---

## 10. Minimal Stdlib-Only Framing Reference (`< 100` Lines)

Every language with POSIX sockets and a JSON parser can implement `owo-ctl/v1` framing with zero third-party dependencies:

- **Rust (`std::io`):**
  ```rust
  let mut hdr = [0u8; 4];
  stream.read_exact(&mut hdr)?;
  let len = u32::from_be_bytes(hdr) as usize;
  if len == 0 || len > 262_144 { return Err(Error::FrameBounds); }
  let mut buf = vec![0u8; len];
  stream.read_exact(&mut buf)?;
  check_json_depth(&buf, 64)?;
  ```
- **Swift (`Darwin` + `Foundation`):**
  ```swift
  let hdr = try readExact(fd, count: 4)
  let len = hdr.withUnsafeBytes { $0.load(as: UInt32.self).bigEndian }
  guard (1...262_144).contains(len) else { throw OwoCtlError.frameBounds }
  let payload = try readExact(fd, count: Int(len))
  try checkJsonDepth(payload, maxDepth: 64)
  let obj = try JSONSerialization.jsonObject(with: payload)
  ```
- **Python (`struct` + `json`):**
  ```python
  n = struct.unpack("!I", recv_exact(sock, 4))[0]
  assert 1 <= n <= 262_144
  raw = recv_exact(sock, n)
  check_json_depth(raw, 64)
  msg = json.loads(raw.decode("utf-8"))
  ```
- **Java (`DataInputStream`):**
  ```java
  int n = in.readInt();
  if (n <= 0 || n > 262_144) throw new IOException("frame bounds");
  byte[] raw = in.readNBytes(n);
  if (raw.length != n) throw new EOFException();
  checkJsonDepth(raw, 64);
  ```
