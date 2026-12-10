# Product Design Document: OwO Room

**OwO Room** (`OwO-Workshop/owo-room`) is a **Layer 2 (Dev)** à-la-carte, local-first, zero-cloud direct P2P WebRTC voice, video, screen-share, and Phase 3 terminal co-working room daemon in **The OwO Line**. Governed by [`CHARTER.md`](../CHARTER.md) Pillar 2 exception #4 (**User-Initiated Direct P2P Session Boundary**), it enforces **zero idle ports**, **zero cloud/SaaS/telemetry**, **mandatory Pillar 5 knocking-room admission**, strict separation between the local `owo ui room` control plane and `libexec/owo-roomd`'s ephemeral guest HTTPS/WSS plane, fragment-only `#<payload>` universal join links, automatic `OwO Speak` visible `REC` broadcast, and full 3-surface parity (`owo room <action>`, `owo mcp --service room`, `owo ui room`).

---

## 1. Product Description

### What It Does
- **Zero-Cloud Direct P2P Rooms (`libexec/owo-roomd`):** Starts an ephemeral, user-initiated direct P2P WebRTC session (`2..=16` peers, default `5`) with zero OwO-hosted signaling, relay, or account servers. When no session is active, `libexec/owo-roomd` binds **zero listening network ports** (`zero_idle_ports = true`, `zero_cloud_relay = true`).
- **Universal Join Links & Fail-Closed Deep Links:** Emits shareable universal join links (`https://owoworkshop.dev/room/<id>#<payload>`) whose join secret stays strictly inside the URL fragment (`#<payload>`) so it is never transmitted to `owo-site` or HTTP logs, paired with the shared `OwO Mux.app` deep link (`owo://room/join`) that always opens a fail-closed Join confirmation sheet and never auto-joins silently.
- **Four User-Controlled Ingress Modes (`funnel | serve | lan | custom`):** Reaches guests over Tailscale Funnel (`funnel`), Tailscale Serve (`serve`, tailnet-only), local RFC 1918 LAN (`lan`), or an explicit user-configured HTTPS origin (`custom`, requiring `public_url` matching `^https://` with no whitespace/control chars). Optional BYO TURN credentials live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), never in `~/.config/owo/room.toml`.
- **Mandatory Pillar 5 Knocking-Room Admission & Strict Plane Separation:** Guests never auto-enter; incoming knocks are rate-limited and bounded (`rate_limit_per_min`, `max_pending_knocks`, `knock_ttl_secs`) until the host explicitly admits or rejects them via `owo ui room` or a Pillar 5 Micro-Approval Card. Local host controls run exclusively on `owo ui room` (`owo-ui://` `0600` `AF_UNIX` or ephemeral `127.0.0.1` + `X-OwO-Token`, `connect-src 'self'`), strictly isolated from `owo-roomd`'s ephemeral guest HTTPS/WSS plane.
- **`OwO Speak` Auto-REC Broadcast & Phase 3 Terminal Co-Working:** Watches `OwO Speak` runtime recording state via `owod` `state.watch` (`speak.runtime`, with Pillar 1 direct `speak/control.sock` fallback) to broadcast a mandatory visible `REC` indicator to all peers whenever local transcription is active (`require_visible_indicator = true`). Phase 3 adds opt-in terminal co-working (`default_mode: off | read-only`, `allow_unapproved_remote_input = false`) bridged safely with `OwO Mux`.

### Who It Is For
- Developers and teams using **The OwO Line** (`OwO Mux`, `OwO Speak`, `OwO Control`) who want fast, private, zero-SaaS pair-programming calls, screen sharing, and controlled terminal co-working directly from their Apple Silicon Mac without Zoom/Discord accounts or third-party cloud relays.

### What It Is NOT
- **Not an always-on network daemon:** `libexec/owo-roomd` opens zero listening network sockets when idle (`zero_idle_ports = true`) and shuts down its ephemeral guest listener automatically when a session ends or hits `idle_shutdown_secs`.
- **Not a cloud SaaS, account-walled service, or hosted SFU/TURN provider:** Zero OwO-hosted signaling, zero OwO-hosted TURN relays, zero accounts, zero telemetry.
- **Not a product-private settings web server or silent auto-joiner:** Local host settings, knocking-room approvals, and Micro-Approval Cards live strictly on `owo ui room` (owned by `owo-control`), never on the guest HTTPS/WSS plane; `owo://room/join` never connects without explicit human confirmation.
- **Not an unconstrained remote shell:** Phase 3 terminal co-working is opt-in, defaults to `off` / `read-only`, caps `max_shared_panes`, and forbids unapproved remote PTY input.

### 5 Non-Negotiable Core Quirks

| # | Quirk | Binding Architectural Contract |
|---|---|---|
| **1** | **Zero Idle Ports & Zero Cloud Relay** | `zero_idle_ports = true` and `zero_cloud_relay = true` are hard `const` invariants. Zero network listeners exist outside an explicit user-started session, and zero OwO cloud signaling/relay servers exist. |
| **2** | **Fragment-Only `#<payload>` Join Secret & Open-Redirect Guardrail** | Universal join links (`https://owoworkshop.dev/room/<id>#<payload>`) keep the join secret strictly in the URL fragment (`#`). The static `owo-site` handoff page validates `https://` target origins fail-closed and never transmits `#<payload>` over HTTP. |
| **3** | **Strict Control-Plane vs. Guest-Plane Separation** | Host settings, peer admission, and Micro-Approval Cards run exclusively on `owo ui room` (`owo-ui://` `0600` `AF_UNIX` or ephemeral `127.0.0.1` + `X-OwO-Token`, `connect-src 'self'`). `owo-roomd`'s ephemeral guest HTTPS/WSS listener serves remote WebRTC SPA, room signaling, and Phase 3 approved PTY WSS only. |
| **4** | **Mandatory Knocking Room & Immediate Kill-Switches** | Guests never auto-enter (`require_knocking_room = true`); host admits guests explicitly, `services.room` follows Start-Free Default `allow` with opt-in `prompt-user` Micro-Approval Cards in `mcp-policy.toml`, and kill-switches (`stop`, `kick_peer`, `reject_knock`, `revoke_terminal_share`, `mute_local`) execute immediately. |
| **5** | **Visible `OwO Speak` Auto-REC Broadcast & 4-Tier Testing (`RULE-030`)** | Local `OwO Speak` recording state (`owod` `state.watch` `speak.runtime` + Pillar 1 `speak/control.sock` fallback) broadcasts a mandatory visible `REC` indicator (`require_visible_indicator = true`) to all peers. Enforces Unit -> Integration -> Sim -> Agent Fuzzing across signaling, ingress, lobby limits, and plane isolation. |

---

## 2. Canonical Identity

| Attribute | Value |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-room` (Layer 2 Dev, à-la-carte) |
| **Persona Suite** | **OwO Dev** / à-la-carte (composes optionally with `OwO Mux` for docked `owo ui room` + `owo://room/join` + Phase 3 terminal co-working, and `OwO Speak` for visible auto-REC broadcast) |
| **CLI & Daemon** | CLI: `owo room <action>` (via `bin/owo`; zero standalone `$PATH` binary) · Daemon (off `$PATH`): `libexec/owo-roomd` (`aarch64-apple-darwin`) |
| **WebView Surface** | `owo ui room` (local host control plane via `owo-control`, `.owo-spec/ui-kit/` + 9 `.owo-spec/themes/`, `owo-ui://` `0600` `AF_UNIX` inside `OwO Mux` `--surface room` or ephemeral `127.0.0.1` + `X-OwO-Token` loopback tab, `connect-src 'self'`) |
| **Ephemeral Guest Plane** | `owo-roomd` session-scoped HTTPS/WSS listener (active only during a user-started room; serves remote WebRTC guest SPA, room signaling, and Phase 3 approved PTY WSS only — zero host settings/control routes) |
| **Universal Join Link** | `https://owoworkshop.dev/room/<id>#<payload>` (fragment-only `#<payload>` secret; static `owo-site` handoff) |
| **Deep Link** | `owo://room/join` (shared `OwO Mux.app` custom URL scheme; always opens fail-closed Join confirmation sheet, never auto-joins silently) |
| **Drop-In Manifest** | `share/owo/components/room.json` (self-describing drop-in manifest declaring CLI routing, MCP discovery, `owo ui room` surface, `csp_opt_in: []`, `supports_mux_metal_stage: false`, and `purge_metadata`) |
| **Config (non-secret)** | `~/.config/owo/room.toml` (`0600`, validated against `schemas/v1/room.schema.json`; zero plaintext TURN secrets) |
| **Credential Storage** | macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, zero iCloud sync) for optional BYO TURN credentials only; zeroized in RAM on drop |
| **Control Socket** | `~/Library/Application Support/owo/room/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`; standalone fallback when `owod` is absent) |
| **MCP Wire Prefix** | `owo_room_*` (routed via `owo mcp --service room`; `services.room` in `~/.config/owo/mcp-policy.toml`, Start-Free Default `allow`) |
| **Target Boundary** | Host Daemon & CLI: `aarch64-apple-darwin` (`libexec/owo-roomd` off `$PATH`) · Remote Guest Client: zero-install WebRTC browser SPA served from the host's ephemeral session listener |
| **Env Vars** | `OWO_ROOM_*` |
| **Homebrew Dependency** | `depends_on "owo"` (Mandatory Shared Runtime Core Rule); zero forced sibling product installs |
| **License** | Apache-2.0 |

---

## 3. Direct P2P Session Architecture, Join Links, Ingress Modes & Manifest

### Architecture & Plane Separation

```text
[Host: owo room <action> / owo mcp --service room / owo ui room]
   |  (0600 AF_UNIX: owod.sock -> ~/Library/Application Support/owo/room/control.sock,
   |   getpeereid() + LOCAL_PEERTOKEN; local UI over owo-ui:// or 127.0.0.1 + X-OwO-Token, connect-src 'self')
   v
[libexec/owo-roomd (aarch64-apple-darwin, off $PATH)]
   |-- Idle state: ZERO listening network ports (zero_idle_ports = true)
   |-- Config: ~/.config/owo/room.toml (0600, schemas/v1/room.schema.json; zero secrets)
   |-- BYO TURN secret (optional): macOS Keychain (WhenUnlockedThisDeviceOnly, zeroized on drop)
   |-- OwO Speak REC watcher: owod state.watch (speak.runtime) -> Pillar 1 fallback: speak/control.sock
   |-- Phase 3 Co-Working bridge: opt-in read-only / per-pane approved PTY via OwO Mux control.sock
   '-- Active session ONLY -> Ephemeral Guest HTTPS/WSS Plane (strictly separated from owo ui room)
         |-- Serves: remote WebRTC guest SPA + room signaling WSS + Phase 3 approved PTY WSS ONLY
         |-- Rejects: any host settings, config write, or local control API route
         |-- Knocking Room: rate-limited, bounded pending queue + short TTL -> host Pillar 5 admission
         '-- Ingress: funnel | serve | lan | custom (validated https:// public_url)
```

### Universal Join Link & `owo-site` Static Handoff Open-Redirect Guardrail
- **Canonical format:** `https://owoworkshop.dev/room/<id>#<payload>` where `<id>` is an opaque room identifier and `#<payload>` encodes the ephemeral host ingress endpoint, room fingerprint/certificate pin, and one-time knocking token.
- **Fragment-only secret invariant:** Because `#<payload>` lives strictly in the URL fragment, RFC 3986 browsers never transmit it in HTTP requests to `owoworkshop.dev` (`owo-site`), CDN edges, or proxy access logs.
- **`owo-site` static handoff open-redirect guardrail:** The static `/room/` page on `owo-site` parses `#<payload>` strictly client-side with zero third-party requests and enforces fail-closed URL validation before rendering any handoff button:
  1. Accepts **only** `https://` target origins (explicitly rejecting `javascript:`, `data:`, `file:`, `vbscript:`, `http://`, protocol-relative `//`, embedded credentials `user:pass@`, whitespace/control chars, and unparseable URLs).
  2. Never performs an automatic `window.location` redirect on page load; displays the validated host origin and room ID clearly and requires an explicit user click to either launch **`owo://room/join`** (for OwO users) or open the host's ephemeral guest WebRTC SPA in the browser.
  3. Never forwards `#<payload>` to query strings, referrer headers (`Referrer-Policy: no-referrer`), or external analytics.

### Shared `OwO Mux.app` Deep Link (`owo://room/join`)
- Registered on **`OwO Mux.app`** as a scoped non-settings deep link under [`policies/security.md`](../policies/security.md) §9 (never a product-private settings scheme).
- Invoking `owo://room/join#<payload>` keeps the ephemeral join secret strictly in the URL fragment (never in query strings), validates the parsed room ID and `https://` host origin fail-closed, and **always opens a Join confirmation sheet** inside `OwO Mux` showing the room ID, target host origin, and mic/camera default-muted toggles. It **never auto-joins silently** and never transmits media or knocking requests until the human clicks **Join**.

### Ingress Modes (`funnel | serve | lan | custom`)

| Mode | Reachability | Requirements & Fail-Closed Guardrails |
|---|---|---|
| **`funnel`** | Public internet via local Tailscale Funnel | Explicitly user-selected per session; ephemeral port bound only while session is active and torn down on `owo_room_stop` or `idle_shutdown_secs`. |
| **`serve`** | Private tailnet only via local Tailscale Serve | Restricted to authenticated peers on the host's tailnet; zero public internet exposure. |
| **`lan`** | Local RFC 1918 network only | Binds only to user-selected LAN interface during active session with self-signed TLS fingerprint pinned in `#<payload>`; zero public internet exposure. |
| **`custom`** | User-provided reverse proxy / custom HTTPS origin | Requires `ingress.public_url` matching `^https://` with zero whitespace or control characters (enforced in `schemas/v1/room.schema.json`); `http://` or missing `public_url` fails closed. |

### Drop-In Component Manifest (`share/owo/components/room.json`)
Installed at `$(brew --prefix)/share/owo/components/room.json` (validated against `schemas/v1/component-manifest.schema.json`) so `owo-control` / `owod` discovers **OwO Room** dynamically with zero central registry edits:
- `service_id`: `"room"`, `display_name`: `"OwO Room"`, `binary_path`: `"libexec/owo-roomd"`
- `default_policy_tier`: `"allow"` (optional; defaults to `"allow"` per Start-Free Default)
- `ui_surface`: `{ "surface": "room", "title": "Room", "description": "Direct P2P voice, video, screen-share & terminal co-working", "bundle_dir": "ui" }`
- `csp_opt_in`: `[]` (strict default-deny `script-src 'self'` on local `owo ui room` control plane), `supports_mux_metal_stage`: `false`
- `cold_start`: `{ "kind": "libexec" }`
- `purge_metadata`: `{ "runtime_dir": "room", "keychain_service": "dev.constdecimalserrno.owo-room.turn" }` (Tier-2 `--purge-data` deletes the Keychain BYO TURN item first via `SecItemDelete` using `keychain_service`, then removes `~/Library/Application Support/owo/room/` and `~/.config/owo/room.toml`).

---

## 4. `OwO Speak` Auto-REC Broadcast & Phase 3 Terminal Co-Working

### `OwO Speak` Auto-REC Broadcast
- **Primary path (`owod` `state.watch`):** `libexec/owo-roomd` subscribes to `owod`'s live `StateTable` via `state.watch` on the `speak.runtime` key to detect local [`OwO Speak`](owo-speak.md) meeting recording/transcription transitions in real time with zero polling.
- **Pillar 1 standalone fallback (`speak/control.sock`):** When `owod` is absent, `owo-roomd` falls back directly to `~/Library/Application Support/owo/speak/control.sock` (`0600` `AF_UNIX`, `getpeereid()` + `LOCAL_PEERTOKEN`) to observe `speak.runtime` recording state.
- **Mandatory visible indicator invariant:** `owo_speak_rec_broadcast.require_visible_indicator = true` is a hard `const` invariant. Whenever local `OwO Speak` recording is active during a room session (whether started manually or via opt-in `auto_rec_on_session_start`), `owo-roomd` broadcasts a signed session state event so every connected peer's UI displays an unmistakable **REC** indicator. Silent/hidden recording broadcast suppression is forbidden.

### Phase 3 Terminal Co-Working
- **Opt-in & read-only by default for remote guests:** Controlled by `[coworking]` in `~/.config/owo/room.toml` (`enabled`, `default_mode: off | read-only`, `max_shared_panes`, and hard `const` `allow_unapproved_remote_input = false`).
- **Read-only pane streaming:** Sharing an [`OwO Mux`](owo-mux.md) terminal pane streams sanitized read-only terminal output over the authenticated Phase 3 PTY WSS channel only after the host shares the pane (`owo_room_share_terminal`).
- **Per-pane approved remote input (remote guests vs. local agents):** `allow_unapproved_remote_input = false` blocks **uninvited/unapproved remote guests** over the P2P room boundary only — remote peer keystrokes are disabled by default until granted per-pane, per-peer (`owo_room_grant_terminal_input`), tagged in the session audit log, and instantaneously revocable via `owo_room_revoke_terminal_share` or `owo_room_kick_peer`. Local agent MCP calls (`owo_room_*`, `owo_mux_*`) obey `~/.config/owo/mcp-policy.toml` (Start-Free Default: `allow`, with opt-in `prompt-user`, `read-only`, `deny`, or `deny_pty_descendants = true` via `LOCAL_PEERPID`).

---

## 5. `owo_room_*` 3-Surface Parity & Pillar 5 MCP Tool Table

Every room lifecycle, peer admission, media, co-working, and configuration action routes through the exact same core command layer across **CLI (`owo room <action>`)**, **MCP (`owo mcp --service room`)**, and **WebView (`owo ui room`, inside `OwO Mux` `--surface room` or loopback tab)**:

| `risk_tier` (Advisory) | MCP Tool (`owo_room_*`) | CLI Equivalent (`owo room ...`) | Purpose & Guardrails |
|---|---|---|---|
| **`read_only`** | `owo_room_status` | `status` | Inspect daemon state, active session status, ingress mode, idle timer, and `OwO Speak` REC broadcast state |
| **`read_only`** | `owo_room_list_peers` | `peers list` | List admitted peers, media/screen-share flags, and terminal co-working permissions |
| **`read_only`** | `owo_room_list_knocks` | `knocks list` | List pending knocking-room requests with peer display names, knock timestamps, and remaining TTL |
| **`read_only`** | `owo_room_get_join_link` | `link` | Return the active session's universal join link (`https://owoworkshop.dev/room/<id>#<payload>`) when a session is running |
| **`read_only`** | `owo_room_coworking_status` | `coworking status` | Inspect Phase 3 shared panes, mode (`off`/`read-only`/approved-input), and active remote input grants |
| **`privileged`** | `owo_room_start` | `start` | Start a user-initiated room session and bind the ephemeral guest HTTPS/WSS plane (governed by `mcp-policy.toml`, default `allow`; opt-in `prompt-user` stages Micro-Approval Card showing ingress mode & `max_peers`) |
| **`privileged`** | `owo_room_admit_peer` | `admit <knock_id>` | Admit a knocking guest into the active room (guests never auto-enter; governed by `mcp-policy.toml`, opt-in `prompt-user` stages Micro-Approval Card showing guest identity & fingerprint) |
| **`privileged`** | `owo_room_share_terminal` | `share-terminal <pane_id>` | Share an `OwO Mux` pane in Phase 3 read-only co-working (governed by `mcp-policy.toml`, opt-in `prompt-user` stages Micro-Approval Card showing pane title & cwd) |
| **`privileged`** | `owo_room_grant_terminal_input` | `grant-input <pane_id> <peer_id>` | Grant revocable remote PTY input on an already-shared pane (`allow_unapproved_remote_input = false` in `room.toml`; opt-in `prompt-user` stages Micro-Approval Card) |
| **`write`** | `owo_room_config_write` | `config set` | Update `~/.config/owo/room.toml` (forbids plaintext TURN secrets; opt-in `prompt-user` stages exact TOML diff Micro-Approval Card) |
| **`write`** (Kill-Switch) | `owo_room_stop` | `stop` | **Kill-switch:** immediately terminate the active room, disconnect all peers, and close all ephemeral listening sockets (restoring zero idle ports) |
| **`write`** (Kill-Switch) | `owo_room_kick_peer` | `kick <peer_id>` | **Kill-switch:** immediately disconnect a peer, drop their WebRTC/WSS session, and revoke any co-working grants |
| **`write`** (Kill-Switch) | `owo_room_reject_knock` | `reject <knock_id>` | **Kill-switch:** immediately reject and evict a pending knock from the lobby queue |
| **`write`** (Kill-Switch) | `owo_room_revoke_terminal_share` | `revoke-terminal <pane_id>` | **Kill-switch:** immediately stop streaming a shared terminal pane and revoke all remote input grants |
| **`write`** (Kill-Switch) | `owo_room_mute_local` | `mute` | **Kill-switch:** immediately mute local microphone/camera/screen-share tracks fail-closed |

---

## 6. 4-Tier Testing Contract (`RULE-030`)

| Tier (`RULE-030`) | Budget | Scope & Required Assertions | Enforcement |
|---|---|---|---|
| **1. Unit** | `< 1 s` | Universal join link parser & fragment-only `#<payload>` encoder, `owo-site` open-redirect URL validator (`https://` only), `owo://room/join` deep-link parser, ingress mode validation (`custom` requires `https://` `public_url`), lobby rate-limiter & TTL eviction, `room.toml` Pillar 2 invariants | `cargo test` (`#![deny(warnings)]`, zero `.unwrap()` on untrusted input) |
| **2. Integration** | `1–5 s` | `owo_room_*` 3-surface parity (`CLI <-> MCP <-> owo ui room`), zero-idle-port socket verification before start & after `owo_room_stop`, strict control-plane vs. guest-plane route isolation (guest listener rejects local control APIs), `OwO Speak` `state.watch` (`speak.runtime`) + Pillar 1 `speak/control.sock` fallback REC broadcast, Keychain-only BYO TURN lookup & RAM zeroization | Headless `owo-roomd` + `0600` `AF_UNIX` integration suite |
| **3. Sim** | `2–10 s` | Simulated multi-peer knocking-room storm, `max_peers` / `max_pending_knocks` cap enforcement, `idle_shutdown_secs` auto-teardown, Phase 3 terminal co-working grant + instant kill-switch revocation, and `OwO Speak` REC toggle transitions | Deterministic session simulator (`--features sim`, zero sim symbols in release) |
| **4. Agent Fuzzing** | `100k+` ops | Fuzz malformed `#<payload>` fragments, `owo://room/join` injection strings, open-redirect schemes (`javascript:`, `data:`, `//evil.tld`, CRLF), oversized WSS signaling frames, lobby flood / expired-knock replay, guest-to-control-plane route pivots, and prompt-injected MCP calls attempting silent `start`/`admit`/`share_terminal` | `OwO Harness` `agent-fuzzing` + corpus fuzzer |

---

## 7. Security-to-a-Fault Threat Model & Invariants

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 exception #4 and [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Zero Idle Ports** | Always-on daemon exposing local ports or attack surface when not in a call | `zero_idle_ports = true` hard `const`. `libexec/owo-roomd` binds zero TCP/UDP/HTTPS/WSS ports when idle; ephemeral listener binds only on explicit `owo_room_start` and closes immediately on `owo_room_stop` or `idle_shutdown_secs`. |
| **Zero Cloud / SaaS & Keychain-Only BYO TURN** | Hosted relay eavesdropping, telemetry phone-home, or plaintext TURN passwords in TOML/git | `zero_cloud_relay = true` hard `const`. No OwO cloud backend exists. Optional BYO TURN credentials live exclusively in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), zeroized on drop; `credential`/`password`/`secret`/`token`/`api_key` keys are forbidden in `room.toml`. |
| **Fragment-Only Join Secret & `owo-site` Handoff** | Join secret leaking into `owo-site` HTTP logs or open-redirect phishing via crafted links | Secret stays strictly in `#<payload>` (never transmitted over HTTP). Static `owo-site` handoff rejects non-`https://` targets fail-closed, never auto-redirects, and sets `Referrer-Policy: no-referrer`. |
| **Deep Link (`owo://room/join`)** | Malicious webpage or chat link silently auto-joining a hostile room or leaking mic/cam | Registered on shared `OwO Mux.app`; validates target fail-closed and always opens a Join confirmation sheet with mic/cam muted by default — never auto-joins silently. |
| **Mandatory Knocking Room** | Uninvited guests silently entering a call or flooding the host with approval popups | `require_knocking_room = true` hard `const`. Lobby enforces `rate_limit_per_min`, `max_pending_knocks`, and `knock_ttl_secs`; guests receive zero media or signaling until explicitly admitted. |
| **Control Plane vs. Guest Plane** | Remote guest accessing host settings, config, or Micro-Approval Cards | Local `owo ui room` (`owo-ui://` `0600` `AF_UNIX` or `127.0.0.1` + `X-OwO-Token`, `connect-src 'self'`) is strictly isolated from `owo-roomd`'s ephemeral guest HTTPS/WSS plane, which serves remote WebRTC SPA, signaling, and approved PTY WSS only. |
| **`OwO Speak` Auto-REC Broadcast** | Host recording/transcribing a call without peers knowing | `require_visible_indicator = true` hard `const`. `owo-roomd` watches `owod` `state.watch` (`speak.runtime`) with Pillar 1 `speak/control.sock` fallback and broadcasts visible `REC` state to all peers. |
| **Phase 3 Terminal Co-Working** | Remote guest typing arbitrary commands into host terminals | Opt-in only (`default_mode: off | read-only`), capped by `max_shared_panes`, `allow_unapproved_remote_input = false` (`const` in `room.schema.json`); remote input requires explicit per-pane host approval and supports instant kill-switch revocation. |
| **Pillar 5 MCP Governance** | Unwanted room start, peer admission, or shell sharing when guardrails are enabled | `services.room` follows the Start-Free Default (`allow`); users can opt into `read-only`, `prompt-user` (1-click Micro-Approval Card), or `deny` per-service or per-action (`owo_room_start`, `owo_room_admit_peer`, `owo_room_share_terminal`, `owo_room_config_write`) in `mcp-policy.toml`. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 12)

Normative visual design: [Figma Page 12 — OwO Room](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-13) (`3` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 3-Tab Layout (`Active Room · People & Settings · Recordings`):**
  1. **`Active Room`** — Visual meeting room with live camera/avatar tiles, **glowing active-speaker ring**, unmistakable **`● REC`** badge, and inline **Knocking Queue** for host admission.
  2. **`People & Settings`** — Peer roster, ingress mode (`funnel | serve | lan | custom`), BYO TURN status, and terminal co-working share grants.
  3. **`Recordings`** — Local encrypted recording and `OwO Speak` transcript archive.

---

## 8. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/room.toml` against `schemas/v1/room.schema.json`, and uses `.owo-spec/ui-kit/` + `.owo-spec/themes/` for `owo ui room`.
- **With OwO Control ([`products/owo-control.md`](owo-control.md), `depends_on "owo"`):** Uses `owo-control` as the shared runtime core for `owo room <action>`, `owo ui room`, `owo config`, `owo mcp --service room`, `owod` `state.watch`, and Pillar 5 Micro-Approval Cards; `libexec/owo-roomd` still runs standalone over its direct `control.sock` if `owod` is absent.
- **With OwO Mux ([`products/owo-mux.md`](owo-mux.md)):** Hosts `owo ui room` (`--surface room`) over `owo-ui://` `0600` `AF_UNIX`, owns the shared `owo://room/join` custom URL scheme (fail-closed Join confirmation sheet), and bridges Phase 3 terminal co-working panes through `OwO Mux`'s `LOCAL_PEERPID`-guarded control plane.
- **With OwO Speak ([`products/owo-speak.md`](owo-speak.md)):** Subscribes to `speak.runtime` via `owod` `state.watch` (or Pillar 1 direct `~/Library/Application Support/owo/speak/control.sock` fallback) to broadcast mandatory visible `REC` indicators whenever local meeting transcription is active.
- **With `owo-site` (`https://owoworkshop.dev/room/<id>#<payload>`):** Hosts the zero-backend static handoff page with strict `https://` origin validation and zero automatic redirects.
