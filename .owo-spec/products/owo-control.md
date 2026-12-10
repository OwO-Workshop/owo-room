# Product Design Document: OwO Control & Unified CLI (`owo` / `owo ui` / `owo mcp`)

**OwO Control** and the unified **`owo`** CLI form the **Layer 1 Control Plane** of **The OwO Line** (`OwO-Workshop/owo-control`). **`owo`** is the **single user-facing CLI on `$PATH`** across The OwO Line (`owo <service> <action>`, `owo ui`, `owo mcp`, `owo state`, `owo config`, `owo abilities`, `owo health`, `owo run`, `owo update`, `owo daemon`, `owo install`/`uninstall`, `owo doctor`). Together with the on-demand **`owo ui`** One Master UI Shell (with deep-linking via `owo ui <surface>[/<path>]`), **`owo mcp`** (sole user-facing MCP stdio entry point), and the off-`$PATH` `libexec/` daemons/helpers (optional `launchd` socket-activated **`owod`** hub daemon on `owo-ctl/v1`, ephemeral **`owo-fetch`** downloader, and socket-activated **`owo-hw-broker`**), they unify configuration, brokered live state, schema-driven dynamic CLI dispatch, live ability discovery, modular MCP routing, hardware control, and à-la-carte verified installation across every OwO product — distributed cleanly via **`Formula/owo.rb`** (`bin/owo` on `$PATH` only; helpers in `libexec/`) with **zero separate SwiftUI `.app`** while keeping **`OwO Mux`** focused as the single native Agent Cockpit.

> **Architecture Decision (Headless OwO Line, Mandatory Shared Runtime Core & Standalone SwiftUI `OwO Control.app` Retired):** The OwO Line is **headless**: `OwO Mux.app` is the one app window, `OwO Speak`'s `Fn` dictation pill is the one runtime overlay, and no product ships a native settings window or a menu-bar status item. Under the **Mandatory Shared Runtime Core Rule**, `owo-control` (`owo` CLI / `Formula/owo.rb`) is the one lightweight shared runtime core (`depends_on "owo"` in Homebrew for OwO products) so `owo ui <product>`, `owo config`, `owo mcp`, and Micro-Approval Cards always work out of the box, while every other product stays 100% optional and à-la-carte. Every product's settings, inspector, hardware configuration (`owo ui hardware`), and trust-boundary approval UI opens through the one trusted path **`owo ui <surface>[/<path>]`** (or the **`/owo`** OwO Helper agent skill) using `.owo-spec/ui-kit/` + `.owo-spec/themes/` — as a webview session in `OwO Mux` over `owo-ui://` (`0600` `AF_UNIX`, **0 TCP ports**) OR in a hardened ephemeral `127.0.0.1` + 32-hex `X-OwO-Token` browser tab (`ui_guard.rs`) that auto-exits on close. See [§3a `owo ui` Launcher Contract (Normative)](#3a-owo-ui-launcher-contract-normative).

---

## 1. Product Description

### `owo` CLI + On-Demand One Master UI Shell (`owo ui`)
A pure-Rust Apple Silicon (`aarch64-apple-darwin`) CLI and on-demand local WebView server built on **`owo-config-core`** (dual-licensed `MIT OR Apache-2.0`), owning `~/.config/owo/*.toml` validation, comment-preserving atomic writes, and `< 5 ms` (`2.5-4 ms`) `kqueue` hot reload across every running OwO product.

Running **`owo ui`** (no args) opens the single unified **OwO Master UI Shell** — with a dynamic sidebar populated from verified drop-in component manifests plus live `StateTable` 6-state badges — and **`owo ui <surface>[/<path>]`** deep-links directly into any built-in (`config`, `install`, `approve`) or verified registered component panel mounted inside that master shell ([open-world surfaces](#open-world-surfaces)), styled by **`.owo-spec/ui-kit/`** and **`.owo-spec/themes/`** (9 shared presets, default `owo_brass`, `< 30 kB` self-hosted OFL fonts, zero external URLs):
- **Inside `OwO Mux.app` (primary):** Opens as a [webview session](#mux-webview-sessions) in `OwO Mux`'s `WKWebView` via custom scheme **`owo-ui://`** bridged to a `0600` `AF_UNIX` socket (`getpeereid()` + `LOCAL_PEERTOKEN`) — **0 TCP ports**.
- **Outside `OwO Mux` (zero lock-in):** Spawns an ephemeral `127.0.0.1` loopback server hardened by `ui_guard.rs` (`Origin`/`Host` loopback allowlist, 32-hex `X-OwO-Token` header, `64 KiB` body / `64` JSON depth caps), opens the user's browser, and exits automatically when the tab closes or idles out.
- **Agent-invocable (`/owo` OwO Helper skill, `skills/owo/SKILL.md`):** Any coding agent can bootstrap all installed OwO MCPs, launch targeted inspectors, or surface **Micro-Approval Cards** (`OwOUI.confirmApproval`) when opted into `prompt-user` in `mcp-policy.toml` using the exact same shared UI kit and fail-closed verification path.

### Unified `owo mcp` Router & `owo-hw-broker`
A zero-network `~2 MB` `arm64` Rust MCP stdio router (`< 5 ms` cold start, invoked via `owo mcp`) living strictly **outside** `OwO Mux.app`. It routes underscore-named wire tools (`owo_<service>_<action>`) over `0600` `AF_UNIX` sockets governed by `~/.config/owo/mcp-policy.toml` (Start-Free Default: `allow` when absent; opt-in `read-only` / `prompt-user` / `deny`; fail-closed to `deny` if an existing policy file is malformed, symlinked, or group/world-writable). For desk hardware on macOS, a `launchd` socket-activated Rust daemon (**`owo-hw-broker`**, placed in `libexec/`) holds exclusive ownership of USB CDC Port 2 (`VID 0x303A`) and IOKit Vial HID (`0xFF60/0x61`) with `0%` idle CPU/RAM when unplugged, replacing the `60-90 MB` per-agent Node.js `@owo-workshop/mcp` bridge.

### 3-Zone Modular Installer (`owo-fetch` + Offline Verifier)
An à-la-carte package manager and add-on installer backed by `OwO-Workshop/homebrew-owo` and offline `.owo-pkg` air-gap bundles. It splits runtime UI/TCC/vaults (**Zone B1**, zero network), network download (**Zone B2**, `owo-fetch`, zero TCC), and cryptographic verification (**Zone B3**, offline SHA-256 + SLSA + notarization + zero-network entitlements lint) into separate OS trust boundaries.

### Who It Is For
- Apple Silicon developers using one or more products in The OwO Line who want one crisp, theme-synced control plane for shared themes, profiles, MCP permissions, hardware tuning, and verified add-ons — via CLI, as an `OwO Mux` webview session, or in any browser — without installing a second heavyweight desktop `.app` or turning `OwO Mux` into a bloated "everything app."

### What It Is NOT
- **Not a standalone SwiftUI `.app`:** Standalone `OwO Control.app` is retired in favor of `owo` + `owo ui <product>` distributed via `Formula/owo.rb`.
- **Not a mandatory resident daemon or forced sibling-product monolith (Pillar 1 Standalone-First):** While `owo` (`Formula/owo.rb`) serves as the one lightweight shared runtime core (`depends_on "owo"` in Homebrew so `owo ui <product>`, `owo config`, `owo mcp`, and Micro-Approval Cards work out of the box), it never forces installs of sibling products (`OwO Mux`, `OwO Speak`, `OwO Macros`, `OwO Maker`, `OwO Print`, `OwO Harness`). The optional **`owod`** hub daemon (`dev.constdecimalserrno.owod`) is `launchd` socket-activated (`0%` idle CPU/RAM, Zone B1 zero-network) and strictly non-mandatory: every OwO product stays **100% standalone** if `owod` is absent, stopped, or unreachable (reading `~/.config/owo/*.toml` via local `kqueue` and serving its direct `control.sock`), and `owo ui` starts on demand and exits cleanly when closed.
- **Not an Electron bundle or cloud web app:** Uses macOS's built-in `WKWebView` (inside `OwO Mux`) or the user's existing browser with `< 30 kB` self-hosted OFL fonts, strict CSP, and zero external network fetches.
- **Not an auto-mutator of external agent configs (`ADR-0004`):** Never silently edits `~/.claude.json`, `~/.codex`, `~/.gemini`, or Cursor config files. Ships `owo mcp print`, `owo mcp doctor`, and interactive-TTY / Micro-Approval-gated `owo mcp register --apply`.

---

## 2. Canonical Identity

| Surface | OwO Control (`owo` / `owo ui`) | Optional Hub (`owod`) | Unified `owo mcp` | `owo-hw-broker` | `owo-fetch` |
|---|---|---|---|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-control` + `owo-spec/{schemas/v1,protocols/owo-ctl/v1,themes,ui-kit}/` | `OwO-Workshop/owo-control` + `owo-spec/protocols/owo-ctl/v1/` | `OwO-Workshop/owo-control` (`crates/owo-mcp`) | `OwO-Workshop/owo-control` (`crates/owo-hw-broker`) | `OwO-Workshop/owo-control` (`crates/owo-fetch`) |
| **CLI / Binary** | `bin/owo` (sole `$PATH` CLI: `<service> <action>`, `ui`, `config`, `mcp`, `state`, `abilities`, `health`, `run`, `update`, `daemon`, `install`, `uninstall`, `doctor`) | `libexec/owod` (`launchd` socket-activated, optional, off `$PATH`) | `owo mcp` (sole user-facing MCP stdio entry point; subcommand of `bin/owo`) | `libexec/owo-hw-broker` (`launchd` socket-activated, off `$PATH`) | `libexec/owo-fetch` (ephemeral internal helper, off `$PATH`) |
| **macOS App & Bundle ID** | CLI + on-demand One Master UI Shell (`owo ui`, zero `.app`) | LaunchAgent (`dev.constdecimalserrno.owod`) | `bin/owo` subcommand (`~2 MB` `arm64`, zero `.app`) | LaunchAgent (`dev.constdecimalserrno.owo-hw-broker`) | App-Sandboxed helper (`dev.constdecimalserrno.owo-fetch`) |
| **Trust Zone** | Zone B1 (zero network) + Zone B3 (offline verifier) | Zone B1 (zero network) | Zone B1 (zero network) | Zone B1 (zero network) | Zone B2 (`network.client` ONLY, zero TCC) |
| **Config & Policy** | `~/.config/owo/owo.toml` + open-world `<service_id>.toml` overlays (`0700`/`0600`) | `~/.config/owo/{owo,mcp-policy}.toml` (`0600`) | `~/.config/owo/mcp-policy.toml` (`0600`, opt-in; default `allow`) | `~/.config/owo/hardware.toml` | Allowlisted TLS 1.3 or `--from-file .owo-pkg` |
| **Runtime & Sockets** | `owo-ui://` (`0600` `AF_UNIX` in Mux) or ephemeral `127.0.0.1` + `X-OwO-Token`; drop-in `owo-component.json` / `share/owo/components/` manifests | `~/Library/Application Support/owo/{owod,ui}.sock` (`0600` `AF_UNIX`, `owo-ctl/v1`, `DARWIN_USER_TEMP_DIR` fallback); `approvals/` | `~/Library/Application Support/owo/mcp/audit.jsonl` | `~/Library/Application Support/owo/hardware/broker.sock` (`0600`) | Ephemeral `0700` staging dir (atomic handoff to B3) |
| **Shared Libraries** | `owo-config-core` (`MIT OR Apache-2.0`), `owo-ipc`, `.owo-spec/{ui-kit,themes}/` | `owo-config-core`, `owo-ctl/v1` (zero async runtime) | `owo-config-core`, `owo-ipc` | `owo-ipc`, USB CDC COBS+CRC16 Wire v1, IOKit Vial HID | Pinned SHA-256 + TLS 1.3 only |
| **Distribution** | Homebrew Formula `Formula/owo.rb` (`bin/owo` on `$PATH` only; `aarch64-apple-darwin`) | Bundled in `Formula/owo.rb` under `libexec/owod` (optional LaunchAgent) | Bundled in `Formula/owo.rb` (`owo mcp`, `~2 MB`) | Bundled in `Formula/owo.rb` under `libexec/owo-hw-broker` | Bundled in signed `Formula/owo.rb` under `libexec/owo-fetch` |
| **License** | Apache-2.0 (CLI/daemons) · `MIT OR Apache-2.0` (`owo-config-core`) | Apache-2.0 | Apache-2.0 | Apache-2.0 | Apache-2.0 |

---

## 3. Architecture & Key Components

### 3-Zone Filesystem & Configuration Split

1. **Zone 1 - Declarative Non-Secret Config (`~/.config/owo/`, dir `0700`, files `0600`):**
   - `owo.toml` (shared hub: `[theme]` with canonical 9-preset enum from `themes/themes.json`, `[agents.*]`, `[hotkeys]`, `[security]`, `[profiles.*]`).
   - Open-world per-product overlays (`<service_id>.toml`, matching `^[a-z0-9][a-z0-9_-]{0,31}\.toml$`) validated dynamically against each component's signed `config_schema_path` (or `owo-spec/schemas/v1/*.schema.json` for core products). Single-product installations have zero dead config sections, and adding a new product requires zero central schema or registry edits.
   - `mcp-policy.toml` (opt-in permissions layer defaulting to `allow` when absent; optional `immutable_via_mcp = true` lock; fails closed to `deny` if an existing file is malformed, symlinked, or group/world-writable).
   - Zero secrets, zero PII, zero personal dictation dictionaries or snippets.
2. **Zone 2 - Physically Isolated Per-Product Runtime State, Unified `approvals/` Store & AEAD Vaults (`~/Library/Application Support/owo/`, dir `0700`, files `0600`):**
   - Per-product isolated runtime directories (`~/Library/Application Support/owo/<service_id>/`): each product owns its own storage format (flat JSON, private single-owner SQLite under `umask(0o077)` for high-churn queues/history, or `.owoe` `AES-256-GCM` ARMv8 hardware-crypto vaults + macOS Keychain / Secure Enclave `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), alongside its `AF_UNIX` `control.sock`. A single shared monolithic SQLite database across products is prohibited (`CHARTER.md` Pillar 2).
   - **Unified Micro-Approval Card store (`~/Library/Application Support/owo/approvals/`):** Single hub-owned `0700`/`0600` directory where `owod` stages and consumes Pillar 5 `apr_*.json` approval cards across all products, with Pillar 1 per-product fallback (`approvals/apr_*.json`) when `owod` is absent.
   - Ephemeral OpenSSH `ControlMaster` sockets live strictly in per-user `$DARWIN_USER_TEMP_DIR/owo-ssh/` (`0700`), never world-writable `/tmp`.
3. **Zone 3 - Harness Workspace (`$OWO_HOME`, default `~/.owo`, Trust Zone A):**
   - Pull-only workflow rules, guides, and skills (including `/owo` in `skills/owo/SKILL.md`). Signed Zone B apps never auto-execute Zone A scripts.

### `owo-config-core` & `< 5 ms` Hot-Reload Engine
- **Single parser, zero re-parse drift:** Replaces fragmented config parsing across products with one pure-Rust library (`MIT OR Apache-2.0`), exposed to Swift surfaces via static C FFI (`libowo_config.a`) and to Bash/Python scripts via `owo config export-env`.
- **Event-driven watcher:** Directory-FD `kqueue` opened with `O_EVTONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` on a dedicated `QOS_CLASS_UTILITY` Efficiency-core thread. `2 ms` trailing debounce plus `(ino, mtime, blake3)` echo suppression delivers **`2.5-4 ms`** end-to-end reload at **`0%` idle CPU**.
- **Atomic writes & fail-closed rollback:** Writes acquire an advisory `flock` lockfile, edit via comment-preserving `toml_edit`, write to a `0600` `mkstemp` file in the same directory, call `fsync`, and atomically swap via `rename(2)`. Any syntax or schema violation retains the Last-Known-Good `Arc<EffectiveConfig>` and emits a non-fatal diagnostic banner without dropping live PTYs or recordings.

### On-Demand One Master UI Shell (`owo ui`)
- **Single design system & theme source:** Embeds `.owo-spec/tokens/tokens.css`, `.owo-spec/themes/themes.css`, `.owo-spec/ui-kit/owo-ui.css`, `.owo-spec/ui-kit/owo-ui.js`, and `.owo-spec/ui-kit/fonts/` (`< 30 kB` OFL-1.1 fonts). Changing `[theme].preset` updates `document.documentElement.dataset.owoTheme` instantaneously across every open WebView, `OwO Mux`, and `OwO Speak`'s Metal pill.
- **Dual zero-lock-in transport:**
  1. **`OwO Mux` webview session:** While `OwO Mux` is running (including Mux's own `Cmd+,` and quiet `+` Add-ons), `owo ui` serves over a `0600` `AF_UNIX` socket mounted into `OwO Mux`'s `WKURLSchemeHandler` under **`owo-ui://`** — **0 TCP ports** opened on the host.
  2. **Standalone browser fallback:** Outside `OwO Mux`, `owo ui` binds an ephemeral `127.0.0.1:0` loopback socket guarded by `ui_guard.rs` (`Origin`/`Host` loopback allowlist, per-session 32-hex `X-OwO-Token`, `64 KiB` body / `64` JSON depth caps) and auto-exits cleanly on tab close or idle timeout.
- **Hardware Configurator (`owo ui hardware`) & OwO Macros (`owo ui macros`):** `owo ui hardware` serves the hardware configuration bundle built in `owo-hardware` (OwO Terminal AMOLED/RGB/Foley, OwO Pad 4-layer Vial keymaps, WebGL 3D Digital Twin `.glb` exported via `owo-maker` / **Blender 5.2.1 LTS**, backed by `owo-hw-broker` `IOKit` USB CDC Port 2 `VID 0x303A` + `IOKit` Vial HID `0xFF60/0x61`, zero Chrome WebSerial permission popups; inside `OwO Mux` `WKWebView` reaches the Pad through `owo-hw-broker` Vial HID, while `owo-hardware/host/web/` remains a public demo and non-Mac recovery fallback — "OwO Studio" is retired as a separate product). `owo ui macros` (and `owo ui macros/setup`) serves the standalone [**OwO Macros**](owo-macros.md) configuration, keypad profiles (`owo-pad`, `wooting-uwu`, `custom`), `F13` Hop / `F16`–`F18` macro actions, and Accessibility/Automation permission status with the OwO Macros logo.

### Optional `owod` Hub Daemon, Thin Facades & `owo-ctl/v1` Control Protocol
- **Normative specs:** Wire protocol in [`protocols/owo-ctl/v1/SPEC.md`](../protocols/owo-ctl/v1/SPEC.md) (`u32 BE` length-prefixed UTF-8 JSON, `1..=262_144` B, max JSON depth `64`) and full hub lifecycle, state machine, launchd plist template, and thin-facade contract in [`protocols/owo-ctl/v1/OWOD.md`](../protocols/owo-ctl/v1/OWOD.md).
- **`0%` idle footprint (`dev.constdecimalserrno.owod`):** Pure `kqueue` LaunchAgent activated on demand via `launchd` `Sockets` over `owod.sock` + `ui.sock` (`SockPathMode = 384` [`0o600`] inside `0700` `~/Library/Application Support/owo/`, with `confstr(_CS_DARWIN_USER_TEMP_DIR)` fallback to stay `<= 103` B `SUN_LEN`). Clean idle exit at zero clients (`0%` CPU / `0 MB` RAM), `< 5 ms` wake, graceful `update.drain` handoff for `owo-update`/`owo-ship` with zero dropped registrations, and strictly Zone B1 (zero network entitlements).
- **Brokered Logical Store, Live Ability Aggregation & Unified Command Router:** Connected products register their `AbilityManifest` (`commands[]`, `events[]`, `surfaces[]`) on `hello` -> `register`. `owod` serves `abilities.get` (plus optional offline cached schemas for installed-but-stopped services), maintains a retained in-memory **`StateTable`** (`state.publish`, `state.get`, `state.watch`, `state.delta` with 6-state `summary_state`, `<= 4 KiB` `RULE-036`-scanned metadata, auto-cleared on disconnect/`NOTE_EXIT`), serves policy-gated `config.get` and per-service `config.<service_id>.changed` notifications, routes `command.invoke` under single-point `~/.config/owo/mcp-policy.toml` evaluation (default `allow`; opt-in `read-only` / `prompt-user` / `deny`, opt-in `deny_pty_descendants`, and single-use Micro-Approval tokens persisted in the unified hub-owned `~/Library/Application Support/owo/approvals/` store), aggregates `health.report`/`health.get`, fans out `theme.set`/`config.changed`, orchestrates centralized fleet updates (`update.check`, `update.prepare`, `update.drain`, `update.apply`, `hub.draining`), and relays policy-gated metadata-only `event.emit` (`<= 4 KiB`) — strictly forbidding PTY byte streams, raw audio PCM, large CAD blobs, raw transcripts, or secrets (`RULE-036`).
- **Centralized fleet updates (`owo update`):** All OwO product updates flow through `owo-control` / `owod` (`OWOD.md` §3.4), eliminating ad-hoc per-app updaters. `update.check` diffs live connected + installed-but-stopped versions against `release` / `homebrew` / optional local `dev` `.play-kit` manifests; `update.apply` obeys `~/.config/owo/mcp-policy.toml` (executes directly under default `allow`, or requires CLI interactive/`--yes` / 1-click Micro-Approval Card when `prompt-user` is opted in), asks running apps via `update.prepare` so active print jobs or dictations are never interrupted unless `force: true`, verifies SHA-256 + code signature/notarization in Zone B3 **before** draining any app (`update.drain` with `deadline_ms`), performs atomic swap + health verification with automatic rollback on failure/timeout, and applies updates in deterministic order (leaf products `speak`, `macros`, `print`, `maker`, `harness` -> `mux` -> `owod` last via `hub.draining` + `launchd` bound-FD handoff).
- **Thin facades over `owod`:**
  - **`owo mcp`:** Thin MCP stdio facade whose `tools/list` is driven by `owod` `abilities.get` (`owo_<service>_<action>`) and whose `tools/call` forwards to `owod` `command.invoke`, emitting `notifications/tools/list_changed` on live registry changes (including `registry.changed` from drop-in manifest installs/removals).
  - **`owo ui`:** Attaches directly to warm `ui.sock` (zero cold `owo ui serve-socket` spawns or per-product socket probing; instant `theme.set`/`config.changed` fan-out), serves the **One Master UI Shell** mounting each installed component's verified `ui_surface.bundle_dir` with live `StateTable` 6-state sidebar badges, and includes a built-in **Control Console / Mini-Terminal** panel in `owo ui config`:
    - **Default mode — Live Command I/O Stream:** Live, `RULE-036`-redacted control-plane feed of `owo-ctl/v1` commands & responses flowing through `owod` (method, target service, caller origin, latency, ok/error status, approval state — zero secrets or data-plane payloads).
    - **Interactive Send mode:** Toggleable mode to manually compose and dispatch typed `command.invoke` calls (e.g. `mux.open_session`, `speak.health`, `*.version`, with `abilities.get` autocomplete) routed through the exact same `mcp-policy.toml` + Pillar 5 Micro-Approval gate as CLI/MCP callers (zero shell execution).
  - **`owo` CLI:** Sole `$PATH` CLI supporting schema-driven `owo <service> <action> [--flag val]` + generated `owo <service> --help` / `owo <service> <action> --help` ([§3b](#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative)), alongside `owo state {get|watch|query}`, `owo abilities`, `owo health`, `owo run <service>.<command>` (explicit/scriptable alias), `owo update [--check] [--channel release|homebrew|dev] [--dry-run] [--yes] [--force]`, and `owo daemon {install|uninstall|status|restart|drain}` talking to `owod.sock` with dual-stack fallback to per-service `control.sock` and offline cache + cold-start activation (never falling back on security denials).
    - **`owo state`:** `owo state get [--service <id>] [--key <k>] [--json]` reads retained live entries from `owod`'s `StateTable`; `owo state watch [--service <id>] [--key <k>] [--json]` streams an immediate snapshot followed by live `state.delta` updates (including `removed: true` on `NOTE_EXIT`); optional `owo state query "<SQL>"` executes read-only SQL over an **ephemeral `:memory:` SQLite projection** materialized on demand from policy-gated `state.get` JSON responses (zero persistent DB files and zero cross-process WAL/`-shm` locking).
- **Pillar 1 Standalone-First fallback (mandatory):** Every OwO product and CLI command MUST remain 100% functional if `owod` is absent, stopped, or unreachable — reading `~/.config/owo/*.toml` directly via local `kqueue`, serving direct `0600` `AF_UNIX` `control.sock` Service RPC v1, and verifying on-disk `approvals/apr_*.json`.

### Unified Modular MCP Router (`owo mcp`) & 100% Agent-User Action Parity (`CHARTER.md` Pillar 5)
- **Mandatory per-product MCP + single `owo mcp` entry point:** Every OwO product exposes its own `0600` `AF_UNIX` `AbilityManifest` / **Service RPC v1** surface (`owo_control_*` / `owo_config_*`, `owo_mux_*`, `owo_speak_*`, `owo_hardware_*`, `owo_macros_*`, `owo_print_*`, `owo_maker_*`, `owo_harness_*`), routed through **`owo mcp`** (`owo mcp`, `owo mcp --service <product>`, `owo mcp --profile {dev,maker,hardware}`) as the single user-facing MCP stdio entry point (retiring duplicate standalone per-product MCP stdio binaries/subcommands). Anything a human user can do in any OwO product routes through the exact same core command layer and is invokable by an agent via MCP.
- **Dual granularity, 3 Persona Suite profiles & live updates:** Run unified `owo mcp` (all installed & policy-allowed services), tightly scoped `owo mcp --service <service_id>` (e.g. `control`, `config`, `mux`, `speak`, `hardware`, `macros`, `print`, `maker`, `harness`, or any registered drop-in component), or the 3 canonical **Persona Suite profiles**: `owo mcp --profile dev` (`owo-control`, `owo-harness`, `owo-mux`, `owo-speak`, `owo-macros`), `owo mcp --profile maker` (`owo-maker`, `owo-print`, paired alongside official Figma MCP), and `owo mcp --profile hardware` (`owo-hardware-terminal`, `owo-hardware-pad`). Every wire tool uses strict underscore naming (`owo_<service>_<action>`), and `kqueue` + IOKit hotplug listeners emit `notifications/tools/list_changed` immediately when apps start/stop or hardware plugs/unplugs.
- **Start-Free Default (`allow`) + Opt-In `mcp-policy.toml`:** Every service defaults to **`allow`** (zero approval prompts when `~/.config/owo/mcp-policy.toml` is absent or minimal `{ "schema_version": 1 }`). Users can opt into `read-only`, `prompt-user` (staging a 1-click human **Micro-Approval Card** in `owo ui` / `OwO Mux` `WKWebView` or Touch ID), or `deny` per-service (`services.<id>.mode`), per-action (`services.<id>.actions.<action>` or `actions.owo_<id>_<action>`), or per-profile (`profiles.<name>`), plus opt-in hardening knobs (`require_touch_id`, `deny_pty_descendants`, `immutable_via_mcp`). Pillar 2 host-security invariants remain always-on:

| Service | Wire Prefix | Default Tier | IPC Verification | Preserved Pillar 2 Invariants & Opt-In Guardrails (`mcp-policy.toml`) |
|---|---|---|---|---|
| **OwO Control & Config** | `owo_control_*`, `owo_config_*` | **`allow`** | `AF_UNIX 0600` + `owo-config-core` | Atomic `0600` writes, `RULE-036` secret scan; opt-in `immutable_via_mcp = true` or `prompt-user` for config/install writes |
| **OwO Mux** | `owo_mux_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` + `LOCAL_PEERPID` | Kernel peer auth; opt-in `deny_pty_descendants = true`, `read-only`, or `prompt-user` on orchestration tools |
| **OwO Speak** | `owo_speak_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Encrypted `.owoe` vaults, Keychain-only keys, raw audio & vault keys never exported; opt-in `require_touch_id = true` or `prompt-user` |
| **OwO Hardware** | `owo_hardware_*` | **`allow`** | `launchd` socket + `getpeereid()` + `LOCAL_PEERTOKEN` | Exclusive USB CDC Port 2 (`VID 0x303A`) + IOKit Vial HID; opt-in `prompt-user` on `factory_wipe`, `espflash`, or Vial EEPROM writes |
| **OwO Macros** | `owo_macros_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Schema-validated `macros.toml`, argv-only execution; opt-in `read-only` or `prompt-user` on writes/exec |
| **OwO Maker** | `owo_maker_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Zero cloud uploads (`ADR-0014`), `local_only: true`, argv-only subprocesses; opt-in `read-only` or `prompt-user` on baseline writes |
| **OwO Print** | `owo_print_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Pinned RFC 1918 / link-local LAN IPs only (`lan_only: true`, `allow_public_ips: false`), Keychain-only Access Codes; opt-in `prompt-user` (with live bed frame) on physical actions |
| **OwO Engine** | `owo_engine_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Zero-network Zone B1 (`local_only: true`), Rhai sandbox caps; opt-in `read-only` or `prompt-user` on baseline/publish/config writes |
| **OwO Pixel** | `owo_pixel_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Zero-network Zone B1 (`local_only: true`), symlink/atomic guards, live human Takeover Lock; opt-in `read-only` or `prompt-user` on exports/overwrites |
| **OwO Room** | `owo_room_*` | **`allow`** | `AF_UNIX 0600` + `getpeereid()` + `LOCAL_PEERTOKEN` | Zero idle ports, zero cloud relay, Keychain-only TURN, mandatory knocking room & visible REC; opt-in `read-only` or `prompt-user` on `start`/`admit`/`share_terminal` |
| **OwO Harness & Monitor** | `owo_harness_*` | **`allow`** | `AF_UNIX 0600` / local Zone A | `auto_execute_in_zone_b: false` invariant; opt-in `read-only` or `prompt-user` on Zone A actions |

### 3-Zone Installer, Drop-In Component Manifests & Generic Tier-2 Crypto-Shred
- **Self-Describing Drop-In Component Manifests (zero fragile `installed.json` or hardcoded registries):** Component discovery reads self-describing drop-in manifests plus live `lstat()` / `getpeereid()` socket probes:
  - **Code-signed `.app` casks:** `Contents/Resources/owo-component.json` inside each signed `.app` bundle (verified via LaunchServices + `SecStaticCodeCheckValidity` against the OwO Developer ID Team ID).
  - **`libexec/` formulae:** `$(brew --prefix)/share/owo/components/<service_id>.json` (non-symlink `O_NOFOLLOW`, whose referenced `binary_path` is verified against the OwO Developer ID Team ID).
  - **Manifest fields:** Every drop-in manifest declares `service_id` (`^[a-z0-9][a-z0-9_-]{0,31}$`), `binary_path`, `direct_socket`, `config_file`, `config_schema_path`, `ui_surface` (including `surface`, `title`, and `bundle_dir` mounted into the Master UI Shell), optional `csp_opt_in` (`["wasm-unsafe-eval"]` only; JS `unsafe-eval`/`unsafe-inline` forbidden), optional `supports_mux_metal_stage` (boolean enabling Path B native `120 Hz` Metal docking inside `OwO Mux`), `default_policy_tier`, and `purge_metadata` (`runtime_dir`, `bundle_id`, `keychain_service`, `tcc_reset`). Adding or removing a product requires zero central schema or registry edits.
- **3-Zone install pipeline:**
  1. **Zone B1 (`owo` / `owo ui`):** Zero network entitlements. User or local agent invokes `owo install` / `owo update` / `owo_control_install_component` / `owo_control_apply_update` directly (governed by `~/.config/owo/mcp-policy.toml`, Start-Free Default `allow`; stages an *Install* / *Update* Micro-Approval Card only when opted into `prompt-user`).
  2. **Zone B2 (`owo-fetch`):** App-Sandboxed, one-shot helper holding `com.apple.security.network.client` **only** (zero Microphone, zero Accessibility, zero Keychain, zero home-dir reads). Fetches from allowlisted TLS 1.3 origins or reads a local air-gapped `--from-file <bundle>.owo-pkg`.
  3. **Zone B3 (Offline Verifier):** Zero-network fail-closed gate verifying **pinned SHA-256**, **SLSA Sigstore `.sigstore.json`** provenance, **Developer ID Team ID**, **dual-stapled Apple notarization**, and **zero-network entitlements lint** before committing via atomic `rename(2)` into `/Applications` or `~/.local/bin`.
- **2-Tier Clean Uninstall (Generic `purge_metadata`):**
  - **Tier 1 (Standard):** Removes `.app` bundle / binary, drop-in component manifest, and `launchd` plists; preserves `~/.config/owo/` and encrypted `.owoe` vaults for clean reinstalls.
  - **Tier 2 (`owo uninstall <product> --purge-data` / `brew uninstall --zap`):** Reads the component's verified `purge_metadata` generically with **zero hardcoded per-product switch statements**:
    1. **Crypto-shreds the macOS Keychain key FIRST** (`SecItemDelete` for `purge_metadata.keychain_service`), immediately rendering all APFS snapshots and SSD wear-level blocks of `.owoe` vaults cryptographically unrecoverable.
    2. Deletes `purge_metadata.runtime_dir` (strictly scoped inside `~/Library/Application Support/owo/<service_id>/`, non-symlink) and optional per-product overlay TOML (`config_file`).
    3. Resets component TCC grants via `tccutil reset All <purge_metadata.bundle_id>` when `purge_metadata.tcc_reset` is true.

---

## 3a. `owo ui` Launcher Contract (Normative)

The OwO Line is **headless**: `OwO Mux.app` is the one app window (keeping its standard macOS app menu bar), `OwO Speak`'s dictation pill is the one runtime overlay (never settings), and no product ships a native settings window or a menu-bar status item/menu. Every product's settings, inspector, and approval UI opens through this one trusted path. Product docs link here instead of restating it.

### Three Surfaces for Product Settings & Shared Visual Identity
- **Three equal surfaces:** All product settings and configuration across The OwO Line can be done through three surfaces backed by the same core command layer (`owo <service> <action>` CLI shares the exact same layer) and `owo-config-core` (`~/.config/owo/*.toml`):
  1. **MCP** (`owo_<service>_*` via **`owo mcp`** / `owo mcp --service <product>` / `owo mcp --profile {dev,maker,hardware}`, Pillar 5 100% Agent-User Action Parity),
  2. **Standalone WebView** (`owo ui <surface>[/<path>]` in a hardened ephemeral `127.0.0.1` + 32-hex `X-OwO-Token` browser tab outside `OwO Mux` or with `--browser`),
  3. **Mux Session** (`owo ui <surface>[/<path>]` opened as a first-class `OwO Mux` [webview session](#mux-webview-sessions) over `owo-ui://` `0600` `AF_UNIX`, 0 TCP ports — including via click-through from a `--surface`-targeted [External App Session](owo-mux.md#generic-session-kinds-3-kinds)).
- **Shared visual identity + per-product logo:** Every product surface (both standalone WebView and `OwO Mux` session) shares The OwO Line's visual identity (`.owo-spec/tokens/`, `.owo-spec/themes/` 9 presets, `.owo-spec/ui-kit/`), while displaying **its own product logo** in the surface header and Mux session chrome so products remain unmistakable at a glance.

### One Master UI Shell (`owo ui`) & Launcher Contract
- **Command:** `owo ui [<surface>[/<path>]] [--detach] [--json] [--browser] [--no-open] [--idle-timeout-secs <n>]` is the only way any OwO product opens its settings, inspector, or approval UI (`owo ui serve-socket` is the internal `owo-ui://` backend Mux talks to, not a launcher).
- **One Master UI Shell (`owo ui`, no args):** Opens a single unified **OwO Master UI Shell** whose sidebar/navigation is dynamically populated from verified drop-in component manifests (`Contents/Resources/owo-component.json` and `share/owo/components/<service_id>.json`) paired with live `StateTable` 6-state badges (`idle | thinking | working | happy | alert | sleeping`). Installing or removing a drop-in manifest updates the sidebar live via `registry.changed`.
- **Deep-linking (`owo ui <surface>[/<path>]`) & `owo_control_open_ui` parity:** Deep-links directly into the mounted panel/route inside the single Master UI Shell (e.g. `owo ui macros/setup`, `owo ui hardware/setup`, or `owo ui hardware/viewer`). Paths are relative and validated like `OwOUI.call` endpoints (no `..`, no control characters). The built-in **`owo_control_open_ui`** MCP tool accepts `{ surface, path?, dry_run? }` (e.g. `{ "surface": "hardware", "path": "viewer" }`) for 1:1 parity with `owo ui <surface>/<path>` and `mux.open_ui_surface`, validating `path` fail-closed before routing.
- **State-Driven UI Control (`owod` `StateTable` + `applied_revision` ack):** Agents programmatically drive declarative `owo ui` surfaces (such as `owo ui hardware/viewer`) without WebSockets, open TCP ports, or arbitrary JS eval:
  1. Agent invokes a typed product ability via `command.invoke` (e.g. `hardware.viewer_set_camera`, `hardware.viewer_set_blowout`), which validates inputs against the surface schema (`schemas/v1/hardware-viewer-state.schema.json`), increments monotonic `revision`, and publishes to `owod` `StateTable` (`service_id: "hardware"`, `key: "viewer_state"`).
  2. The mounted WebView polls/syncs declarative state through `OwOUI.call` and coordinates multi-tab/panel updates via `BroadcastChannel("owo-state")`, then acknowledges `applied_revision` back through `OwOUI.call` once rendered.
  3. All traffic stays strictly inside `owo-ui://` (`0600` `AF_UNIX`) or the hardened `127.0.0.1` + `X-OwO-Token` loopback guard under strict CSP (`policies/security.md` §9).
- **Mounted Bundle Integrity & Budget (`ui_hardware_bundle.rs`):** Embedded static WebView bundles mounted by `owo-control` (including `owo ui hardware/viewer` 3D `.glb` models and KiCad 10 `.svg` schematics) are verified fail-closed by `ui_hardware_bundle.rs` against a version-pinned SHA-256 `bundle-manifest.json` (`O_NOFOLLOW` non-symlink checks, exact byte length + SHA-256 per file) within strict resource budgets: **`<= 4 MiB` per file**, **`<= 16 MiB` total bundle**, and **`<= 256` files**.
- **Routing:** If `OwO Mux` is running, the Master UI Shell (or deep-linked panel) opens as a [Mux webview session](#mux-webview-sessions) over `owo-ui://` (`0600` `AF_UNIX`, 0 TCP ports). Otherwise (or with `--browser`) it opens 1 hardened loopback browser tab: `127.0.0.1` + 32-hex `X-OwO-Token`, guarded by `owo-control`'s `crates/owo-cli/src/ui_guard.rs` (`Origin`/`Host` loopback allowlist, `64 KiB` body / `64` JSON depth caps, auto-exit on tab close or idle). `--no-open` prints the URL instead of launching a browser.
- **`--detach`:** Returns as soon as the surface is open instead of blocking for the browser-tab server's lifetime. Daemons always pass `--detach`.
- **`--json`:** Prints one object `{"opened_in": "mux" | "browser" | "none", "url"?: "<loopback url>"}`; `"none"` means `--no-open` (nothing launched); `url` is present for `"browser"` and `"none"`.
- **Sole UI host, `ui_surface.bundle_dir` mounting, scoped WASM CSP & Path B Mux Metal Stage:** **`owo-control` / `owod` is the sole UI host**, serving the Master UI Shell and mounting each installed component's verified `ui_surface.bundle_dir` (non-symlink, inside the signed `.app` bundle or verified Homebrew prefix) under default-deny strict CSP (`script-src 'self'; connect-src 'self'`, zero external URLs). Only a verified manifest declaring `csp_opt_in: ["wasm-unsafe-eval"]` receives `'wasm-unsafe-eval'` on its mounted surface (JS `'unsafe-eval'` and `'unsafe-inline'` remain strictly forbidden). When a verified manifest declares `supports_mux_metal_stage: true` and runs inside `OwO Mux.app`, `OwO Mux` may dock the component's native `120 Hz` Metal viewport directly as a Path B Mux Metal Stage alongside the `owo-ui://` inspector chrome — requiring zero WebView WASM and zero CSP relaxation (`script-src 'self'`). Product-private standalone web servers and UI transports are forbidden ([`policies/security.md` §9](../policies/security.md#9-web-on-demand-local-webview-owo-ui--artifact-hardening)).

### Open-World Surfaces
- **Validation rule (open-world, fail-closed):** Valid surfaces are `{built-ins: config, install, approve} ∪ {verified registered component surfaces matching ^[a-z0-9][a-z0-9_-]{0,31}$}` discovered from verified drop-in component manifests or live `register.abilities.surfaces[]`. Built-ins cover shared `owo.toml`/themes/profiles/Control Console (`config`), add-ons/updates/`.owo-pkg` import (`install`), and unified Micro-Approval Cards (`approve`). Unknown or unregistered surfaces fail closed.
- **Deep links:** `<surface>/<path>` opens a sub-page of that mounted panel inside the Master UI Shell, e.g. `owo ui macros/setup` or `owo ui hardware/setup`. Paths are relative and validated like `OwOUI.call` endpoints (no `..`, no control characters).

### Permission Request Contract
- **Daemon raises TCC:** macOS TCC prompts (Accessibility, Microphone, System Audio, Automation) are raised only by the daemon that needs the grant, never by `owo-control`, the page, or `OwO Mux`.
- **Page asks via RPC proxy:** Pages call `owo-control`'s product RPC proxy `/api/svc/<service>/<tool>`, which forwards into that daemon's `0600` `AF_UNIX` Service RPC v1 under the same token, guard, and `mcp-policy.toml` rules as any other call.
- **Three tools per daemon:** Every daemon that needs a grant exposes a **status** tool (per-permission state), a **request** tool (raises the TCC prompt in-process), and an **open-settings** tool (opens the matching System Settings pane).

### Headless Daemon Lifecycle
- **Relaunch opens settings:** On first run, and whenever the user relaunches an already-running headless daemon (`OwO Macros`, `OwO Speak`; e.g. opening the app again from Finder or Spotlight), the daemon opens its settings with `owo ui <surface> --detach` (`macros` / `macros/setup` or `speak`). Login-item autostart opens nothing.
- **`owo` absent:** The daemon posts a macOS notification with the install command `brew install OwO-Workshop/owo/owo`. No fallback window, UI, or transport.

### Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 07)

Normative visual design: [Figma Page 07 — OwO Control](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-8) (`6` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 6-Tab Layout (`Overview · Config · Approvals · Install · Setup · Console`):**
  1. **`Overview`** — Fleet health, live `StateTable` 6-state badges, and quick deep-links.
  2. **`Config`** — Canonical home for the **live 9-theme picker**, **100% customizable color slots** (`theme.color_overrides` across all 24 tokens in `themes/themes.json` + `theme.ambient_preset` across 6 Vector Ambient presets), and the canonical **`[defaults]`** section (**`default_coding_agent`** / command and **`default_model`** inherited by both Global OwO Helper and coupled Browser Drivers).
  3. **`Approvals`** — **Sole central Pillar 5 Micro-Approval queue** across all OwO products (including `OwO Maker`, `OwO Print`, `OwO Room`, `OwO Hardware`, and `owo update`); individual product UIs do not duplicate approval tabs.
  4. **`Install`** — Modular à-la-carte product installer, fleet updates, and air-gap `.owo-pkg` import.
  5. **`Setup`** — First-run self-healing checks, `owod` daemon status, and shell/MCP integration status.
  6. **`Console`** — Live `RULE-036`-redacted `owo-ctl/v1` Command I/O Stream + toggleable Interactive Send mode.

### Mux Webview Sessions
- **Sessions, not overlays:** Inside `OwO Mux`, each opened surface is a **webview session**: a sidebar session like any other (folders, title, Buddy), several open at once, persisted in `sessions.json`.
- **Never takes over:** Opening a surface creates the webview session for that `<surface>[/<path>]`, or focuses it if it already exists. A surface is never rendered as a Center Stage override on top of another session.
- **`Cmd+,` is Mux-only:** `Cmd+,` inside `OwO Mux` opens `owo ui mux` as a webview session. It is not a line-wide shortcut (other products are headless).

---

## 3b. One-CLI Dynamic Dispatch, Cold-Start Fallback & `libexec/` Layout (Normative)

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 & Pillar 5, **`owo`** is the **single user-facing CLI on `$PATH`** across The OwO Line. All product commands are discovered dynamically from each service's `AbilityManifest` (`CommandSpec`) rather than duplicating hand-maintained per-product CLI parsers.

### Schema-Driven Dynamic Dispatch & Generated `--help`
- **Primary syntax:** `owo <service> <action> [--flag val ...] [--args '<json>'] [--approval-token <apr_...>] [--timeout-ms <n>] [--no-start] [--json]` resolves `<service>.<action>` from `abilities.get` (`CommandSpec.input_schema` + `description`) and dispatches via `command.invoke`.
- **Generated help:**
  - `owo <service> --help` (or `-h`) lists all discovered actions for `<service>` with their `CommandSpec.description`, `risk_tier`, and approval indicator.
  - `owo <service> <action> --help` renders the action's `description`, generated `--kebab-case` flags derived from `CommandSpec.input_schema` (type, required/optional, default, enum values, property description), and global dispatch flags (`--args`, `--json`, `--approval-token`, `--timeout-ms`, `--no-start`).
- **Explicit/scriptable alias:** `owo run <service>.<action> [--args '<json>'] [--approval-token <apr_...>] [--timeout-ms <n>] [--json]` is permanently retained for scripts and automation that prefer raw JSON payloads over flag parsing.
- **Built-in subcommand precedence:** Built-in `owo` subcommands (`ui`, `config`, `mcp`, `state`, `abilities`, `health`, `run`, `update`, `daemon`, `install`, `uninstall`, `doctor`) take precedence over dynamic `<service>` names; no product `service_id` may collide with a built-in subcommand.

### Deterministic Flag Mapping (`CommandSpec.input_schema`, Draft 2020-12)
When translating CLI flags into the JSON object sent in `command.invoke.params.arguments`, `owo` MUST apply these deterministic, fail-closed rules:

| Schema Construct | CLI Flag Form | Parsing & Validation Rule |
|---|---|---|
| Property name (`snake_case`) | `--kebab-case` | Every `_` maps 1:1 to `-` (e.g. `session_id` -> `--session-id`). Unknown flags fail closed with usage and non-zero exit. |
| `boolean` | `--<flag>`, `--<flag>=true\|false`, `--no-<flag>` | Bare `--<flag>` sets `true`; `--no-<flag>` sets `false`; any other value fails closed (`INVALID_PARAMS`). |
| `integer` | `--<flag> <int>` or `--<flag>=<int>` | Base-10 signed 64-bit integer (`i64`); respects schema `minimum`/`maximum` bounds. |
| `number` | `--<flag> <num>` or `--<flag>=<num>` | Finite IEEE-754 `f64` (rejects `NaN`, `inf`, `-inf`). |
| `string` | `--<flag> <str>` or `--<flag>=<str>` | Valid UTF-8 string; validated against schema `minLength`/`maxLength`/`pattern`/`format` if declared. |
| `enum` | `--<flag> <val>` | Value MUST match one of the schema's `enum` literals verbatim; mismatches fail closed listing allowed values. |
| `array` | Repeatable `--<flag> <item>` or `--<flag> '[...]'` | Repeating `--<flag>` appends coerced items in order; a value beginning with `[` is parsed as a strict JSON array and validated against `items`. |
| `object` | `--<flag> '{...}'` | Strict JSON object literal (nesting depth `<= 64`) validated against the property's sub-schema. |
| Escape hatch (`--args`) | `--args '<json>'` | Supplies the full `arguments` JSON object directly (depth `<= 64`). Mutually exclusive with per-property `--<flag>` options (combining both fails closed to prevent ambiguous precedence). |
| Global dispatch flags | `--json`, `--approval-token <apr_...>`, `--timeout-ms <n>`, `--no-start` | `--json` prints one machine-readable JSON object to stdout; `--approval-token` forwards a single-use Pillar 5 token (`apr_<16..64 hex>`); `--timeout-ms` caps invocation timeout (`<= 30_000` ms); `--no-start` disables cold-start activation of stopped services. |

- **Missing required properties & secret scanning:** Missing `required` properties fail closed before IPC with the exact missing `--flag` name(s). Arguments undergo the same `RULE-036` secret scan and `mcp-policy.toml` / Pillar 5 Micro-Approval gate as `owo mcp` and `owo ui`.

### Resolution, Fallback & Cold-Start Activation Precedence
For `owo <service> <action>` and `owo <service> --help`, `owo` MUST resolve targets in this exact order:

1. **Primary (`owod.sock`):** Resolve `owod.sock` per [`SPEC.md` §2.1](../protocols/owo-ctl/v1/SPEC.md#21-deterministic-socket-path-sun_len--103-bytes) and attempt `connect_verified()` with a **`250 ms`** connect timeout -> `abilities.get` + `command.invoke`.
2. **Direct standalone fallback (`control.sock`):** **Only** on `ENOENT`, `ECONNREFUSED`, or `UNAVAILABLE` (hub draining), probe the product's direct `0600` `AF_UNIX` socket `~/Library/Application Support/owo/<service>/control.sock` (or `hardware/broker.sock`) using Service RPC v1 (`service/describe` + `tools/call`) with local fail-closed `mcp-policy.toml` and on-disk `approvals/apr_*.json`.
   - **Never fall back on security/policy denials:** `UNAUTHORIZED`, `PTY_ANCESTRY_DENIED`, `POLICY_DENIED`, `APPROVAL_REQUIRED`, `SECRET_REJECTED`, `PeerUidMismatch`, `SymlinkRefused`, or `InsecurePermissions` MUST fail closed immediately and MUST NEVER fall back.
3. **Offline cache & optional cold-start activation:**
   - **Offline `--help`:** If both `owod.sock` and the service's `control.sock` are offline, read the `0600` non-symlink cached manifest at `~/Library/Application Support/owo/cache/abilities/<service_id>.json` (validated against `abilities.schema.json`) so `owo <service> --help` and `owo <service> <action> --help` still render accurately offline (marking the service as `offline` in the header).
   - **Cold-start activation:** When invoking an action (`owo <service> <action>`) against an installed-but-stopped service discovered via its verified drop-in component manifest (`Contents/Resources/owo-component.json` or `share/owo/components/<service_id>.json`), `owo` MAY cold-start the service (via `launchctl` socket activation, LaunchServices open for headless `.app` daemons, or spawning its `libexec/` helper) and wait bounded by the connect/readiness budget before dispatching; if activation is disabled (`--no-start`) or fails, `owo` fails closed with a plain-English recovery hint.

### `Formula/owo.rb` & Line-Wide `libexec/` / `.app/Contents/MacOS/` Layout
- **`Formula/owo.rb`:** Installs **`bin/owo`** on `$PATH` **only**. Internal daemons and sandboxed helpers — **`owod`**, **`owo-fetch`**, and **`owo-hw-broker`** — MUST be installed in **`libexec/`** (e.g. `$(brew --prefix owo)/libexec/{owod,owo-fetch,owo-hw-broker}`), never symlinked into `bin/`.
- **Product repos & casks:** Every other OwO product keeps its internal daemons and helpers off `$PATH` in **`libexec/`** (`owo-printd`, `owo-maker` daemon, `owo-monitor` TUI helper) or **`.app/Contents/MacOS/`** (`OwO Mux.app`, `OwO Speak.app` + `owo-core.xpc`, `OwO Macros.app`), preserving macOS App Sandbox and TCC boundaries while routing all user CLI invocations through `owo <service> <action>`.

---

## 4. Apple Silicon M-Series Performance Design

Per [`policies/apple-silicon-performance.md`](../policies/apple-silicon-performance.md):

- **Native `aarch64-apple-darwin` Only:** Pure Rust (`-C target-cpu=apple-m1`, LTO, `panic = "abort"`, `--locked`). Zero Intel slices, zero separate SwiftUI desktop `.app` bloat, zero Electron/Chromium bundle, zero Node.js runtime overhead on macOS.
- **`0%` Idle Footprint:** `owo ui <surface>` spawns on demand and exits cleanly when the WebView tab closes; `owo-hw-broker` is `launchd` socket-activated (`0%` CPU / `0 MB` RAM when desk hardware is unplugged).
- **`< 5 ms` Live Reload at `0%` Idle CPU:** `kqueue` dir-FD watching on `QOS_CLASS_UTILITY` Efficiency cores avoids polling completely (`2.5-4 ms` reload latency).
- **`~2 MB` / `< 5 ms` MCP Router:** `owo mcp` starts in `< 5 ms` with `~2 MB` RSS (vs `60-90 MB` RSS per agent for Node `@owo-workshop/mcp`).

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 and [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Local WebView Transports (`owo ui`)** | Cross-origin CSRF, DNS rebinding, rogue local process talking to `owo ui`, or XSS/CDN exfiltration | Inside `OwO Mux`: `owo-ui://` over `0600` `AF_UNIX` (`getpeereid()` + `LOCAL_PEERTOKEN`) opens **0 TCP ports** (and components with `supports_mux_metal_stage: true` render natively in a Path B docked Metal stage with zero WebView WASM). In browser fallback: `127.0.0.1` + `ui_guard.rs` (`Origin`/`Host` loopback allowlist, 32-hex `X-OwO-Token`, `64 KiB` body / `64` depth caps, auto-exit on close). Default-deny strict CSP (`script-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'`), optional manifest-scoped `'wasm-unsafe-eval'` only (`csp_opt_in`), zero external URLs, zero JS `'unsafe-eval'`/`'unsafe-inline'`/`innerHTML`. |
| **3-Zone Privilege Separation (B1/B2/B3)** | A single bug combining TCC/vault access with network exfiltration | Zone B1 runtime binaries hold zero network entitlements (CI-linted); Zone B2 `owo-fetch` holds `network.client` only with zero TCC/Keychain/user-file access; Zone B3 verifies SHA-256 + SLSA + Dev ID + notarization + zero-net entitlements offline before atomic `rename(2)`. |
| **`mcp-policy.toml` & Peer Auth** | Tampered/malformed policy file or unauthorized cross-UID caller | Absent `mcp-policy.toml` defaults to `allow` (Start-Free Default); loaders auto-heal same-UID, non-symlink regular `0644` (group/world-readable) mode drift via `chmod 0600` with a warning log, while any *existing* symlinked (`O_NOFOLLOW`), foreign-UID, non-regular, group/world-writable (`mode & 0o022 != 0`), or corrupt/invalid `mcp-policy.toml` fails closed to `deny` (`fail_closed_on_invalid: true`). `owo-ipc` verifies `getpeereid()` UID and `LOCAL_PEERTOKEN` code signature on every `AF_UNIX` connection, with opt-in `deny_pty_descendants = true` (`LOCAL_PEERPID`) and `immutable_via_mcp = true`. |
| **Hardware Safety via `owo-hw-broker`** | Concurrent serial corruption or accidental hardware flash | Exclusive Port 2 (`VID 0x303A`) ownership eliminates `/dev/cu.usbmodem*` lock collisions; `owo_hardware_*` follows `mcp-policy.toml` (default `allow`; users can opt into `prompt-user` Micro-Approval Cards for `system.factory_wipe`, `espflash`, and Vial EEPROM keymap writes). |
| **Component Discovery** | Spoofed unsigned app or symlinked manifest impersonating an OwO component | Discovery inspects code-signed `Contents/Resources/owo-component.json` (`.app` casks via `SecStaticCodeCheckValidity` against Developer ID Team ID) and non-symlink `$(brew --prefix)/share/owo/components/<service_id>.json` (`libexec/` formulae with verified `binary_path` Developer ID Team ID) plus `lstat()` non-symlink `0600` sockets. |
| **APFS Snapshot Data Persistence** | Deleted encrypted vaults recovered from local APFS snapshots or SSD blocks | Tier-2 `--purge-data` invokes `SecItemDelete` on the `WhenUnlockedThisDeviceOnly` Keychain key **before** unlinking `.owoe` files and resetting TCC. |

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` (including `schemas/v1/*.schema.json`, `tokens/`, `themes/`, and `ui-kit/`) via `scripts/sync-spec.sh` with zero-drift CI.
- **With OwO Mux:** Opens `owo ui <surface>` as [Mux webview sessions](#mux-webview-sessions) over `owo-ui://` (`0600` `AF_UNIX`, 0 TCP ports) on Mux's `Cmd+,`, quiet `+` Add-ons handoff, or CLI invocation; serves `owo_mux_*` over `owo mcp` with `LOCAL_PEERPID` PTY-ancestry protection.
- **With OwO Speak:** Serves `owo ui speak` (opened by the headless daemon per the [lifecycle](#headless-daemon-lifecycle)) for non-secret `~/.config/owo/speak.toml` (`public_glossary`, ASR/cleanup/pill/meetings), Touch ID / Micro-Approval MCP policy, and Zone B2/B3 model downloads or air-gap `.owo-pkg` imports without ever reading plaintext personal vaults.
- **With OwO Hardware (`owo-hardware-terminal`, `owo-hardware-pad`):** Serves `owo ui hardware` (hardware configurator bundle built in `owo-hardware`) backed by `owo-hw-broker` (IOKit Serial + Vial HID + OwO Pad 4-layer keymaps + 3D Digital Twin) and `owo mcp` (`owo_hardware_*` / `--profile hardware`).
- **With OwO Maker (`OwO-Workshop/owo-maker`) & OwO Print (`OwO-Workshop/owo-print`):** Serves `owo ui maker` and `owo ui print`, and routes `owo_maker_*` + `owo_print_*` via `owo mcp --profile maker` alongside official Figma MCP.
- **With OwO Macros (`OwO-Workshop/owo-macros`):** Serves `owo ui macros` (and `owo ui macros/setup`, opened by the headless daemon per the [lifecycle](#headless-daemon-lifecycle)) for `~/.config/owo/macros.toml` keypad profiles, `F13` Hop / `F16`–`F18` macro actions, Accessibility/Automation permissions, and `owo mcp --service macros` (`owo_macros_*`).
- **With OwO Harness & OwO Monitor:** Edits `~/.config/owo/harness.toml` via `owo ui harness`, exports shell env via `owo config export-env`, powers the `/owo` OwO Helper agent skill (`skills/owo/SKILL.md`), and routes `owo_harness_*` over `owo mcp` (governed by `mcp-policy.toml`, while preserving `auto_execute_in_zone_b = false`).

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Shipping a separate standalone SwiftUI `OwO Control.app` GUI (retired in favor of `owo` + `owo ui <surface>` via `Formula/owo.rb`).
- Requiring a mandatory always-on resident daemon or forcing installs of sibling OwO products (optional `owod` is `launchd` socket-activated at `0%` idle, and every product still runs 100% standalone if `owod` is absent or a user hand-edits `~/.config/owo/*.toml`).
- Absorbing terminal multiplexing, ticket triage, ASR inference, or agent execution (those belong strictly to `OwO Mux` and `OwO Speak`).
- Auto-editing third-party agent config files (`~/.claude.json`, Cursor, Codex, Antigravity) without explicit interactive TTY or Micro-Approval Card confirmation.
- Supporting Intel (`x86_64`), Linux, or Windows native GUI builds.

### Open Architecture Decisions
1. **Shared `owo-config-core` Crate Hosting:** Keep canonical JSON Schemas in `owo-spec/schemas/v1/` and decide whether `owo-config-core` lives in `OwO-Workshop/owo-control` (workspace crate) or a dedicated crate path inside `owo-spec/crates/owo-config/` once `OwO-Workshop/owo-control` is initialized.
2. **`owo-hw-broker` Cross-Platform Note:** On Apple Silicon macOS (`aarch64-apple-darwin`), `owo-hw-broker` + `owo mcp` completely replaces Node `@owo-workshop/mcp`; evaluate whether `@owo-workshop/mcp` stays maintained strictly as a fallback for non-Mac hosts or is archived once `owo-hw-broker` reaches v1.0.
3. **`.owo-pkg` Air-Gap Bundle Manifest Format:** Lock exact CBOR/JSON manifest fields (artifact digests, `.sigstore.json` bundle embedding, target drop-in component manifest `owo-component.json` metadata) before cutting the first `owo-control` release.
