# Security-to-a-Fault Policy

Every repository in **The OwO Line** fails closed. Local developer tools sit on high-trust surfaces - PTYs, Unix sockets, SSH tunnels, shell action scripts, USB/HID bridges, and MCP servers - so every boundary is treated as hostile until validated.

---

## 1. Zero-Network OwO Core & 3-Zone Installer Privilege Separation (Zones B1 / B2 / B3)

Across **The OwO Line**, **no Zone B1 runtime binary, daemon, XPC service, static web UI, or hardware firmware may initiate or accept network connections** - zero telemetry, zero update checks, zero cloud APIs, zero external CDN or GitHub API fetches.

- **3-Zone trust separation for installs & updates:**
  1. **Zone B1 (Zero-Network Runtime Apps & Daemons):** Signed, Apple-notarized apps and daemons (`OwO Mux.app`, `OwO Speak.app` / `owo-core.xpc`, `OwO Macros.app`, `owo`, `owo ui`, `owo mcp`, `owo-hw-broker`) hold UI, TCC grants, and encrypted `.owoe` vaults with **zero `com.apple.security.network.client` / `network.server` entitlements** (enforced by CI entitlements lint). User-launched coding agents, shells, `gh`, or SSH sessions running *inside* an `OwO Mux` PTY are the sole runtime network workloads.
  2. **Zone B2 (Ephemeral Zero-TCC `owo-fetch`):** Explicitly user-invoked, short-lived, App-Sandboxed fetcher holding `com.apple.security.network.client` **only** - **zero TCC permissions** (no Microphone, Accessibility, Screen Recording, Keychain, or user home-dir reads). Connects exclusively to allowlisted TLS 1.3 origins or reads offline air-gapped `.owo-pkg` bundles via `--from-file`.
  3. **Zone B3 (Offline Fail-Closed Verifier):** Zero-network verifier gating every downloaded or air-gap byte before anything touches `/Applications` or `~/.local/bin`: validates **pinned SHA-256**, **SLSA Sigstore `.sigstore.json`**, **Developer ID Team ID**, **dual-stapled Apple notarization**, and **zero-network entitlements lint** before atomic `rename(2)`.
- **Strictly scoped LAN-only local-hardware peripheral boundary (`OwO Print`):** `OwO-Workshop/owo-print` (`owo-print` / `owo-printd`) communicates strictly over TLS with user-pinned **RFC 1918** (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) or IPv4 link-local (`169.254.0.0/16`, excluding cloud metadata endpoints `169.254.169.254` IMDS and `169.254.170.2` AWS ECS task metadata) LAN 3D printer IPs (`MQTT :8883`, `FTPS :990`, local camera stream). **Zero internet, zero Bambu Cloud, zero public IPs, zero DNS rebinding** — `LanIpValidator` rejects public IPs, CGNAT (`100.64.0.0/10`), cloud metadata endpoints (`169.254.169.254`, `169.254.170.2`), loopback spoofs, and hostnames fail-closed before socket creation. Printer Access Codes live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), never in `~/.config/owo/print.toml`.
- **Strictly scoped User-Initiated Direct P2P Session Boundary (`OwO Room`, Charter Pillar 2 exception #4):** `OwO-Workshop/owo-room` (`libexec/owo-roomd`) enforces **zero idle ports** (zero listening sockets when no user-initiated room session is active), **zero cloud/SaaS/telemetry** (no OwO-hosted signaling, relay, or account servers), **mandatory Pillar 5 knocking-room admission** (guests never auto-enter; host explicitly admits via Micro-Approval Card or `owo ui room`), and **strict separation** between the local `owo ui room` control plane (`owo-ui://` `0600` `AF_UNIX` or ephemeral `127.0.0.1` + `X-OwO-Token`, `connect-src 'self'`) and `owo-roomd`'s ephemeral guest HTTPS/WSS + WebRTC signaling plane. Optional BYO TURN credentials live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), never in `~/.config/owo/room.toml`.
- **OS-enforced zero-network sandboxing:** Sandboxed core XPC services (such as `owo-core.xpc` in `OwO Speak`) MUST set `com.apple.security.app-sandbox = true` with **zero network entitlements** (neither `com.apple.security.network.client` nor `com.apple.security.network.server`).
- **Build & dependency audits:** CI audits Cargo/Node/Swift dependency trees and app entitlements against accidental HTTP clients, socket listeners, or third-party telemetry SDKs.

---

## 2. 3-Zone Config/Vault Layout, `.owoe` Encryption at Rest & Keychain Crypto-Shred

Configuration, sensitive vaults, and mutable harness workspaces are strictly separated into three zones:

- **Zone 1 - Non-Secret Declarative Config (`~/.config/owo/`, dir `0700`, files `0600`):** Holds `owo.toml`, optional per-product overlays (`mux.toml`, `speak.toml`, `hardware.toml`, `macros.toml`, `print.toml`, `maker.toml`, `harness.toml`, `engine.toml`, `pixel.toml`, `room.toml`), and `mcp-policy.toml`, validated against `schemas/v1/*.schema.json`. Zero secrets, zero PII, zero printer Access Codes, zero BYO TURN credentials (`room.toml` references a Keychain service name only; TURN secrets live exclusively in macOS Keychain with `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), zero personal dictation dictionaries or snippets (`speak.toml` permits non-secret `public_glossary` terms only).
- **Zone 2 - Runtime State & Encrypted `.owoe` Vaults (`~/Library/Application Support/owo/`, dir `0700`, files `0600`):** Sensitive user data persisted to disk (`OwO Speak` meeting transcripts, personal `dictionary.owoe`, `snippets.owoe`, and any opt-in retained audio) MUST be encrypted at rest using the versioned **`.owoe`** authenticated envelope:
  - **Authenticated encryption:** **`AES-256-GCM`** (accelerated by ARMv8 hardware Crypto extensions on Apple Silicon) with a unique 96-bit CSPRNG nonce per record and explicit Associated Authenticated Data (AAD binding format version, record ID, and metadata) so tampering or record swapping fails closed.
  - **Hardware-backed key storage:** Store encryption keys exclusively in the **macOS Keychain / Secure Enclave** with `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` (zero iCloud Keychain sync, zero plaintext keys on disk, zero hardcoded fallback keys).
  - **Memory zeroization & zero default audio retention:** Zeroize sensitive RAM buffers (raw PCM audio, decrypted transcript/dictionary text, key bytes) explicitly on drop. Retain **zero raw meeting audio** on disk unless the user explicitly opts in - and encrypt any opted-in audio under the same Keychain/Secure Enclave key.
  - **Tier-2 Crypto-Shred Uninstall Order (`--purge-data` / `brew uninstall --zap`):** Always invoke **`SecItemDelete`** on the macOS Keychain key **FIRST** (immediately rendering APFS snapshots and SSD wear-level blocks of `.owoe` vaults cryptographically unrecoverable), then delete `~/Library/Application Support/owo/<component>/` and optional overlay TOML, then run `tccutil reset All <bundle-id>`.
  - **Cross-product access via authenticated IPC, never plaintext files:** When another OwO product needs sensitive data (for example, `OwO Mux`'s optional `Transcripts` tab reading `OwO Speak` transcripts), access MUST flow through an opt-in, `getpeereid()` + `LOCAL_PEERTOKEN`-authenticated `0600` Unix domain socket (`control.sock`).
- **Zone 3 - Harness Workspace (`$OWO_HOME`, default `~/.owo`, Trust Zone A):** Pull-only prompts/rules/skills; never auto-executed by signed Zone B1 apps.

---

## 3. File, Directory, IPC Permissions & Opt-In MCP Policy (Fail-Closed Integrity)

- **Directories:** All config, state, cache, socket, and staging directories (`~/.config/owo/`, `~/Library/Application Support/owo/`, `$OWO_HOME/cache/`, `$DARWIN_USER_TEMP_DIR/owo-ssh/`, staging temp dirs) are created with mode `0700`. Reject or fail closed if an existing private runtime/socket directory is group- or world-writable (`mode & 0o022 != 0`).
- **Files & sockets:** Unix domain sockets, state files, caches, and temp files are created with mode `0600` (set `umask(0o077)` before `bind()` / `mktemp` where applicable).
- **Local bindings only:** Local daemons, control servers, and MCP transports bind strictly to Unix domain sockets or `127.0.0.1` / `[::1]`. Never bind `0.0.0.0` or `::` by default.
- **Peer & PTY-ancestry verification:** On macOS Unix domain sockets (`owo-ipc`), verify:
  1. Effective UID matches `geteuid()` via **`getpeereid()`**;
  2. Code-signing identity via **`LOCAL_PEERTOKEN`** (and `SecStaticCodeCheckValidity` against the Developer ID Team ID for discovered `OwOComponent` bundles);
  3. Process-tree ancestry via **`LOCAL_PEERPID`** tagging `CallerOrigin::PtyDescendant`, which blocks PTY-descendant callers with `PTY_ANCESTRY_DENIED` when `deny_pty_descendants = true` is opted into in `mcp-policy.toml` (default: `false`).
- **Start-Free Default + Opt-In `mcp-policy.toml` (`CHARTER.md` Pillar 5):** Every OwO product exposes its own local `0600` `AF_UNIX` Service RPC v1 MCP surface (`owo_<service>_<action>`, standalone and via `owo mcp`) with **100% Agent-User Action Parity** — zero GUI-only capabilities. When `~/.config/owo/mcp-policy.toml` is absent or minimal (`{ "schema_version": 1 }`), every service and action resolves to **`allow`** with zero approval prompts. Users may opt into stricter per-service tiers (`read-only`, `prompt-user`, `deny`), per-action rules (`services.<id>.actions.<action>`, `actions.owo_<id>_<action>`), named profiles, or opt-in hardening knobs (`require_touch_id`, `deny_pty_descendants`, `immutable_via_mcp`). **Pillar 2 file-integrity invariant & `0644` self-healing:** loaders auto-heal same-UID, non-symlink regular `mcp-policy.toml` files whose permissions drifted to `0644` (or other group/world-readable modes without group/world write bits) via `chmod 0600` (with a warning log); if an *existing* `mcp-policy.toml` is symlinked (`O_NOFOLLOW`), foreign-UID, non-regular, group/world-writable (`mode & 0o022 != 0`), or corrupt/invalid TOML, `fail_closed_on_invalid: true` immediately fails closed to `deny` across all services. When a rule resolves to `prompt-user`, the service stages a 1-click human **Micro-Approval Card** (`owo ui` / `OwO Mux` `WKWebView`) or optional Touch ID prompt. Pillar 2 host-security invariants (zero-network Zone B1, LAN-only `OwO Print`, Keychain-only `.owoe` vaults and credentials — raw Keychain keys and raw PCM audio are never exported) remain non-negotiable.
- **Signed component discovery:** Never rely on a mutable unsigned `installed.json` manifest; discover installed OwO components via LaunchServices + code-signed `Info.plist` `OwOComponent` dictionaries + live `lstat()`/`getpeereid()` socket probes.

---

## 4. Zero Shell Injection & Process Execution

- **No shells for subprocesses:** In Rust (`std::process::Command`), Swift (`Process`), and TypeScript (`execFile` / `spawn` with `shell: false`), invoke binaries directly with explicit argv arrays. Never build shell command strings from untrusted data.
- **Zero `eval` / `sh -c`:** Never pass untrusted arguments, filenames, branch names, commit messages, or IPC fields to `eval`, `sh -c`, `bash -c`, or `system()`.
- **Strict shell scripts:** Every shipped shell script starts with `set -euo pipefail`, stays compatible with macOS `/bin/bash` 3.2, double-quotes every variable expansion (`"$var"`), uses `--` before positional paths/flags (`rm -rf -- "$dir"`, `mv -- "$src" "$dst"`), and validates inputs against tight allowlists.
- **SSH command safety:** Any remote command dispatched over SSH validates host aliases against an explicit character allowlist (no leading `-` option injection, no control chars) and passes structured arguments safely without unquoted interpolation.

---

## 5. Input, Path & Symlink Validation

- **Validate at every boundary:** Bound and validate every external input - IPC frames, CLI flags, environment variables, TOML/JSON configs, USB CDC / WebSerial packets, Vial WebHID reports, MCP tool arguments, and URLs.
- **Strict size limits:** Enforce explicit maximum byte/frame lengths before allocating buffers or parsing JSON/TOML/serial payloads. Reject oversized or malformed frames with an error, never a panic.
- **Path traversal & symlink refusal:**
  - Reject NUL bytes, control characters, and `..` traversal components in untrusted paths and archive/sync targets.
  - Reject symlinks at sensitive destinations (socket dirs, config files, `.owo-spec/` sync targets, staging directories) instead of following them blindly.
  - Canonicalize resolved paths and verify they stay strictly inside their expected root directory before reading or writing.

---

## 6. Atomic Writes & Temporary Files

- **No predictable `/tmp` paths:** Never read or write fixed paths under `/tmp` (symlink/TOCTOU attack vector). In particular, OpenSSH `ControlPath` sockets MUST live inside per-user `$DARWIN_USER_TEMP_DIR/owo-ssh/` (`0700`, non-symlink), never `/tmp/cb-ssh-*` or `/tmp/owo-*`.
- **Owned staging directory:** Create temp files and staging directories with `mktemp` / `mktemp -d` inside an owned `0700` directory on the same filesystem as the destination (or `$RUNNER_TEMP` in CI).
- **Atomic swap:** Write temp files at `0600`, flush/sync critical state files (`fsync`), then atomically replace the target via `rename(2)` / `mv` (acquiring an advisory `flock` lockfile for concurrent TOML writers such as `owo-config-core`). Always register cleanup handlers (`EXIT`/`INT`/`TERM` traps in shell; RAII drop guards in Rust) so interrupted runs leave no stale temp files.

---

## 7. Secrets & Environment Hygiene

- **Explicit allowlists:** When spawning agents, MCP servers, or helper commands, construct clean environments using explicit allowlists rather than inheriting arbitrary secrets or forwarding unrelated env vars across IPC boundaries.
- **Zero secret persistence or logging:** Never write API keys, tokens, cookies, or auth headers to logs, crash dumps, statusline caches (`usage.txt`), IPC frames, or artifacts.
- **No hardcoded credentials:** Reach local developer keys only via out-of-repo scoped scripts. Repositories contain zero tokens, keys, or private connection strings.

---

## 8. Language-Specific Safety Rules

### Rust (`owo-control`, `owo-config-core`, `owo-mcp`, `owo-hw-broker`, `owo-mux`, `owo-speak`, `owo-print`, `owo-monitor`, `owo-engine`, `owo-pixel`, `owo-room`)
- Zero `.unwrap()`, `.expect()`, or `panic!()` on untrusted input or I/O (`RULE-025`). Propagate typed errors with context.
- Enforce `cargo clippy --all-targets -- -D warnings` in CI; lint against `unwrap_used` / `expect_used` on production crates where practical.
- Recover poisoned `Mutex` / `RwLock` locks explicitly or return errors rather than panicking.
- Confine `unsafe` strictly to audited FFI (Metal, IOKit, Mach, `libghostty-vt`, `libowo_config.a`) and benchmark-gated `aarch64` SIMD/asm kernels, each with a `// SAFETY:` block proving every invariant.

### OwO Engine (`OwO-Workshop/owo-engine`)
- **Zone B1 zero-network host daemon:** `libexec/owo-engined` carries zero outbound network entitlements; `~/.config/owo/engine.toml` (`0600`, validated against `schemas/v1/engine.schema.json`) pins `local_only = true` and `telemetry.local_only = true` as hard `const` invariants (local opt-in JSONL telemetry only).
- **Subprocess & path safety:** Invoke `blender`, `cargo`, and `wasm-opt` strictly via direct argv arrays (zero `sh -c` / `eval`) with bounded timeouts, rejecting `..` traversal, NUL bytes, and symlink escapes on all workspace and export paths.
- **Control-plane vs. data-plane isolation:** Enforce `256 KiB` RPC frame caps, `4 KiB` event caps, and `30 s` `command.invoke` timeouts on `owod.sock` / `control.sock`; long jobs return a `job_id` immediately and write heavy mesh/texture/build artifacts to `0700` directories passed by ID/path only.
- **Script & guest sandbox:** Rhai (`no_float`) enforces per-tick `max_operations`, `max_call_depth`, and string/array allocation caps with zero filesystem, network, or wall-clock bindings; Phase 3 `wasmi` guest plugins enforce strict fuel metering.
- **Pillar 5 MCP governance:** `services.engine` follows the Start-Free Default (`allow`); users who want approval prompts or read-only limits opt in via `~/.config/owo/mcp-policy.toml` (e.g. `services.engine.mode = "read-only"` or per-action `prompt-user` on `owo_engine_baseline_update`, `owo_engine_build_publish_wasm`, or `owo_engine_config_write`).

### OwO Room (`OwO-Workshop/owo-room`)
- **Zero idle ports & zero cloud relay:** `libexec/owo-roomd` binds zero network ports when no room session is active (`zero_idle_ports = true`, `zero_cloud_relay = true` in `~/.config/owo/room.toml`). No OwO-hosted signaling, TURN, or account backend exists.
- **Fragment-only `#<payload>` join secret:** Universal join links (`https://owoworkshop.dev/room/<id>#<payload>`) carry the ephemeral join secret exclusively inside the URL fragment (`#<payload>`) so browsers never transmit it in HTTP requests to `owo-site` or proxy logs. The static `owo-site` handoff page validates target origins strictly (`https://` only, rejecting `javascript:`, `data:`, `file:`, and unparseable URLs fail-closed) to prevent open redirects.
- **Keychain-only BYO TURN credentials:** Optional user-supplied TURN server secrets live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, zero iCloud sync) and are zeroized in RAM on drop. Plaintext `credential`, `password`, `secret`, `token`, and `api_key` keys are forbidden in `~/.config/owo/room.toml`.
- **Mandatory Pillar 5 knocking-room admission & bounded lobby:** Incoming guests enter a rate-limited knocking room (`rate_limit_per_min`, `max_pending_knocks`, `knock_ttl_secs`) and cannot receive media, signaling, or terminal streams until explicitly admitted by the host.
- **Phase 3 terminal co-working isolation & Pillar 5 MCP governance:** Terminal co-working defaults to `off` / `read-only` with `allow_unapproved_remote_input = false` (host-security invariant in `room.toml`); remote PTY input requires explicit per-pane host approval and is immediately revocable. `services.room` in `mcp-policy.toml` follows the Start-Free Default (`allow`); users may opt into `read-only`, `prompt-user`, or `deny` per-service or per-action (`owo_room_start`, `owo_room_admit_peer`, `owo_room_share_terminal`, etc.) via `mcp-policy.toml`.

### Swift (`OwO Macros` — `OwO-Workshop/owo-macros`, `OwO Speak` Metal Pill)
- Zero force unwraps (`!`), `try!`, or implicitly unwrapped optionals on untrusted config, IPC, or HID/USB input.
- Validate `~/.config/owo/macros.toml` (and migrated `hardware.toml` `[macros]` / `actions.json`) strictly against `schemas/v1/macros.schema.json` via `owo-config-core` (`libowo_config.a`) before executing any action; never execute arbitrary shell strings from untrusted sources without explicit user configuration and safe argument handling.
- Check macOS Accessibility and Input Monitoring permissions explicitly and fail closed with a clear status prompt when absent; sign and notarize with Developer ID (`ADR-0005`) so TCC grants survive upgrades cleanly.

### Hardware CAD/ECAD (`ADR-0014`)
- Zero proprietary cloud-tethered CAD/ECAD tools or cloud URNs (no Autodesk Fusion 360 or EAGLE). All hardware geometry, PCB design, ERC/DRC, and 3D assets execute locally on Apple Silicon via FOSS `build123d` + `KiCad 10` (`kicad-cli`) + `Blender 5.2.1 LTS` so design files never phone home or leak into proprietary clouds.

### TypeScript (`@owo-workshop/mcp`, `owo-hardware` `host/web/` fallback)
- Enable `"strict": true` and `"noUncheckedIndexedAccess": true` in `tsconfig.json`.
- Validate all MCP tool inputs and WebSerial/WebHID responses with runtime schema validators before acting on them.
- Zero `eval`, `new Function`, `innerHTML`, or unsanitized HTML injection.

### Firmware (`ESP32-S3`, `RP2040`)
- Validate packet headers, lengths, and bounds on every USB CDC / HID frame; discard malformed packets without crashing or corrupting display/audio buffers.
- Gate factory-wipe, flash-erase, and bootloader-reset commands behind explicit confirmation/handshake sequences so stray serial noise cannot brick or wipe hardware.

---

## 9. Web, On-Demand Local WebView (`owo ui`) & Artifact Hardening

- **Unified Local-WebView Transports (`owo ui <surface>` & `/owo` OwO Helper agent skill, [launcher contract](../products/owo-control.md#3a-owo-ui-launcher-contract-normative)):**
  - **Inside `OwO Mux.app` (primary):** Webview-session `WKWebView` loads assets exclusively through custom scheme **`owo-ui://`** bridged via `WKURLSchemeHandler` to a `0600` `AF_UNIX` socket verified by `getpeereid()` + `LOCAL_PEERTOKEN` — **0 TCP ports**.
  - **Standalone browser (outside `OwO Mux`):** Ephemeral `127.0.0.1` loopback server protected by `owo-control`'s `crates/owo-cli/src/ui_guard.rs` (`Origin`/`Host` loopback allowlist, 32-hex `X-OwO-Token` header on every mutating/API call, JSON nesting depth cap `64`, body cap `64 KiB`, auto-exit on tab close/idle; never binds `0.0.0.0`).
  - **Product-private UI transports are forbidden (with two explicitly scoped OwO Room boundaries):** Product settings, inspector, and approval UI use only these two `owo-control`-owned transports. No product may ship its own settings UI transport: no product custom URL scheme (e.g. `owo-speak://`), no `file://` settings pages, no product-owned loopback/HTTP server, and no product write-back channel from a page. `owo-ui://` is the shared `owo-control` transport into Mux, not product-private. Two non-settings surfaces keep their own transport: `OwO Mux`'s `owo-artifact://` local-artifact viewer, and `OwO Harness`'s Layer 0 `tools/control-panel` (runs without `owo` installed; opens as a Mux webview session when Mux is live, per `owo-harness#40`). `owo-speak#84` (`owo-speak://` + `file://` settings transport, merged) is out of spec; its removal is tracked in `owo-speak#98`. Under Charter Pillar 2 exception #4 (`OwO Room`), two strictly scoped non-settings exceptions apply:
    1. **Shared `OwO Mux.app` deep link (`owo://room/join`):** Registered on `OwO Mux.app` (not a product-private settings scheme), strictly parses and validates the join target, and **always opens a fail-closed Join confirmation sheet** displaying the room ID and host origin before connecting — **never auto-joins silently**.
    2. **`owo-roomd` ephemeral guest HTTPS/WSS plane:** Active **only** while a user-initiated room session is running (zero idle ports), serving exclusively the remote WebRTC guest SPA, room signaling, and Phase 3 approved PTY WSS. It is **strictly separated** from the `owo ui room` local control plane (`127.0.0.1` + `X-OwO-Token` or `owo-ui://` `0600` `AF_UNIX`, `connect-src 'self'`), which remains the sole surface for host settings, knocking-room approvals, and Micro-Approval Cards.
  - **Native permission prompts stay in the daemon:** Pages never raise TCC prompts; they ask the owning daemon through `/api/svc/<service>/<tool>` ([permission-request contract](../products/owo-control.md#permission-request-contract)).
  - **Opt-in Micro-Approval Cards:** When a rule in `mcp-policy.toml` resolves to `prompt-user`, the service renders an explicit `ui-kit` Micro-Approval Card that fails closed on cancel/`Escape`.
- **Strict Content-Security-Policy:**
  - Static web surfaces (`owo-hardware` `host/web/` fallback and offline HTML artifacts):
    ```text
    default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'none'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'
    ```
  - Interactive local WebViews (`owo ui <product>` over `owo-ui://` or ephemeral `127.0.0.1` + `X-OwO-Token`), default-deny (no WASM):
    ```text
    default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'
    ```
  - **Scoped WASM CSP opt-in (`csp_opt_in: ["wasm-unsafe-eval"]`):** When a verified drop-in component manifest (`schemas/v1/component-manifest.schema.json`) explicitly declares `csp_opt_in: ["wasm-unsafe-eval"]` (for example `owo ui engine` rendering a WebGPU/WASM viewport), `owo-control` appends `'wasm-unsafe-eval'` to `script-src` strictly for that component's mounted surface:
    ```text
    default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'
    ```
    JavaScript `'unsafe-eval'` and `'unsafe-inline'` remain **strictly forbidden** on every surface. Components omitting `csp_opt_in` (or setting `[]`) always receive the default-deny `script-src 'self'` policy.
  - **Path B Mux Metal Stage isolation (`supports_mux_metal_stage: true`):** When a verified component declares `supports_mux_metal_stage: true` and runs docked inside `OwO Mux.app`, `OwO Mux` hosts the native `120 Hz` Metal viewport directly in a dedicated docked Metal stage alongside the `owo-ui://` `WKWebView` inspector chrome. Under Path B, the WebView executes zero WASM and requires **no `'wasm-unsafe-eval'` CSP opt-in** (retaining strict `script-src 'self'`), while control commands and read-only HUD state remain isolated across the `0600` `AF_UNIX` `getpeereid()` + `LOCAL_PEERTOKEN` boundary with zero network entitlements.
- **Zero third-party runtime fetches:** Self-host all scripts, styles, icons, and subsetted OFL webfonts from `.owo-spec/ui-kit/` + `.owo-spec/themes/` (budget `< 30 kB` for `.woff2` fonts). No Google Fonts, analytics scripts, or remote CDNs.
- **No silent telemetry:** WebSerial and WebHID permissions (`owo-hardware` `host/web/` static fallback) are requested only on explicit user click.
- **Viewer screenshot path-only contract (`protocols/owo-ctl/v1/SPEC.md` §7):** Hardware viewer screenshot capture (`hardware.viewer_capture_screenshot` on `owo ui hardware/viewer`) writes `0600` PNG files strictly inside a `0700` local cache directory (`~/Library/Caches/owo/hardware/viewer-screenshots/`) and returns validated file paths + metadata only (`{ path, width, height, revision, sha256 }`); zero base64 image payloads are permitted over `owod.sock` or `ui_http.rs`'s `64 KiB` request/response body cap.

---

## 10. Supply Chain, CI Gates & Privacy (`ADR-0002`)

Every repository in `OwO-Workshop/*` must enforce these CI gates on pull requests and `main`:

| Gate | Requirement |
|---|---|
| **Dependency lockfiles** | `Cargo.lock` / `package-lock.json` / `pnpm-lock.yaml` committed; builds and tests run `--locked` / `--frozen-lockfile`. |
| **Static analysis & SAST** | GitHub CodeQL enabled for supported languages (Rust, Swift, JS/TS, Actions) plus language linters (`clippy -D warnings`, `tsc --noEmit`, `bash -n`). |
| **Dependency audit** | `cargo audit` (and/or `cargo deny`) for Rust; `npm audit --omit=dev` for Node/TS; fail on high/critical unpatched advisories. |
| **Minimal workflow permissions** | Every GitHub Actions workflow sets explicit least-privilege `permissions:` (default `contents: read`). Never interpolate untrusted PR titles/bodies/branches into `run:` blocks. |
| **Spec drift check** | Calls `OwO-Workshop/.github/.github/workflows/check-owo-spec.yml@main` so `.owo-spec/` stays synced with `OwO-Workshop/owo-spec`. |
| **Release versioning & signed provenance** | Annotated SemVer `vX.Y.Z` tags, manifest version sync, `SHA256SUMS.txt`, SHA-pinned `actions/attest-build-provenance` + offline `.sigstore.json` bundles, and fail-closed CI self-verification per [policies/release-and-versioning.md](release-and-versioning.md). |
| **Zero personal leaks (`ADR-0002`)** | Public repos strictly use `constdecimalserrno` / `OwO-Workshop` identity. CI rejects absolute local user/volume paths (`/Users/<name>/`, `/Volumes/<name>/`), Tailscale CGNAT IPs (`100.64.0.0/10`), and private key/token prefixes (`BEGIN .* PRIVATE KEY`, `ghp_`, `gho_`, `sk-ant-`, `sk-proj-`). |
