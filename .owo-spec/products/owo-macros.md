# Product Design Document: OwO Macros

**OwO Macros** is a **Layer 2** standalone headless Apple Silicon macOS global-hotkey and macro daemon in **The OwO Line** (`OwO-Workshop/owo-macros`). Distributed as **`OwO Macros.app`** (`OwOMacros`, Bundle ID `dev.constdecimalserrno.owo-macros`, `brew install --cask owo-macros`), it turns an **OwO Pad**, **Wooting UwU**, or any custom keypad into a zero-latency one-hand remote for coding agents ("talk, hop, confirm") while holding **zero native settings window** and **zero menu-bar status item**.

---

## 1. Product Description

### OwO Macros (`OwO Macros.app` + `owo ui macros` + `owo_macros_*`)
A lightweight, zero-network, native Apple Silicon (`arm64-apple-macos`) Swift daemon (absorbed from `3-key-claude`, previously named `OwO Helper`, and split cleanly out of `OwO-Workshop/owo-hardware` into its own standalone repository) that handles what a browser cannot (`ADR-0013`): OS-level global hotkeys and agent session routing.

- **`F13` Hop (`OwO Mux` First, Then Terminal Fallback):** Pressing the configured hop hotkey (default `F13`) probes `owod.sock` (`owo-ctl/v1`) or `OwO Mux`'s direct `~/Library/Application Support/owo/mux/control.sock` with a bounded timeout (`mux_probe_timeout_ms`, default `<= 500 ms`) and invokes `owo-ctl/v1` `command.invoke` (`mux.next_attention` / `mux.cycle_sessions`) with direct `mux/control.sock` fallback. When `OwO Mux` is absent, it falls back deterministically across configured `fallback_terminals` (`ghostty`, `iterm2`, `terminal`) via AppleScript/Accessibility focus routing.
- **`F16`–`F18` & `macro_1`–`macro_8` Macros:** Binds keypad macro keys (`f16`, `f17`, `f18` for 3-key pads; `macro_1`..`macro_8` for 6-key or custom pads) to strictly typed actions in `~/.config/owo/macros.toml` (`[macros.actions.<slot>]`), where each entry specifies **exactly one** action kind:
  - `type`: Literal text typed into the active application.
  - `run`: Explicit argv array executed directly via `execve` (zero shell interpolation).
  - `script`: Path to a user-owned executable script validated against traversal (`..`) and symlinks.
- **Keypad Profiles (`owo-pad`, `wooting-uwu`, `custom`):** Ships conflict-free hotkey presets for **OwO Pad (3-key)**, **Wooting UwU (6-key)**, and **Custom** keypads, plus configurable `hop_hotkey` overrides.
- **Three-Surface Configuration Contract & Shared Visual Identity:** Per [`products/owo-control.md` §3a](owo-control.md#3a-owo-ui-launcher-contract-normative), all OwO Macros settings, keypad profiles, action bindings, and permission checks are equally reachable through three surfaces backed by the same core command layer and `owo-config-core` (`~/.config/owo/macros.toml`):
  1. **MCP (`owo_macros_*`):** Local `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`~/Library/Application Support/owo/macros/control.sock`), routed via `owo mcp --service macros` (with direct `control.sock` fallback when `owod` is absent; CLI: `owo macros <action>`; Pillar 5 100% Agent-User Action Parity).
  2. **Standalone WebView (`owo ui macros`):** Hardened ephemeral `127.0.0.1` + 32-hex `X-OwO-Token` browser tab (`ui_guard.rs`) outside `OwO Mux` (or with `--browser`), supporting deep links such as `owo ui macros/setup`.
  3. **Mux Session (`--surface macros`):** First-class `OwO Mux` [webview session](owo-control.md#mux-webview-sessions) over `owo-ui://` (`0600` `AF_UNIX`, **0 TCP ports**), including click-through from `--surface macros` [External App Sessions](owo-mux.md#generic-session-kinds-3-kinds).
  - Both WebView and Mux Session surfaces share The OwO Line's visual identity (`.owo-spec/tokens/`, `.owo-spec/themes/` 9 presets, `.owo-spec/ui-kit/`, `< 30 kB` self-hosted OFL fonts, zero external URLs) while displaying the **OwO Macros logo** (Keycap Gray `#949494` / Warm Ink `OwO` face above three 3D XDA keycaps with satin brass base accent).
- **Headless Daemon Lifecycle & Permission Contract:** Holds **zero native settings window** and **zero menu-bar status item**. On first run and whenever the user relaunches an already-running instance from Finder or Spotlight, it invokes `owo ui macros --detach` (or `owo ui macros/setup --detach`); login-item autostart opens nothing. If `owo` is absent, it posts a macOS notification with `brew install OwO-Workshop/owo/owo` ([lifecycle contract](owo-control.md#headless-daemon-lifecycle)). Accessibility and Automation grants are raised exclusively in-process by `OwO Macros` via its permission RPC tools ([permission-request contract](owo-control.md#permission-request-contract)).

### Who It Is For
- Apple Silicon developers using an **OwO Pad**, **Wooting UwU**, or any programmable keypad who want instant one-hand `F13` Hop across `OwO Mux` / Ghostty / iTerm2 agent sessions and programmable `F16`–`F18` / `macro_1`–`macro_8` actions with `0%` idle CPU and zero menu-bar clutter.

### What It Is NOT
- **Not a hardware configurator or firmware flasher:** OwO Terminal USB CDC, OwO Pad QMK/Vial EEPROM keymaps, `espflash`, and the 3D Digital Twin live exclusively in [`OwO-Workshop/owo-hardware`](owo-hardware.md) (`owo ui hardware`). OwO Macros works standalone with zero dependency on OwO Hardware.
- **Not a GUI settings app or menu-bar widget:** Zero native SwiftUI/AppKit settings window and zero `NSStatusItem` menu-bar icon. Configuration opens strictly via `owo ui macros` (or MCP `owo_macros_*`).
- **Not a cloud macro sync service:** Zero network entitlements, zero telemetry, zero remote script downloads.
- **Not Intel (`x86_64`), Linux, or Windows:** Built strictly for Apple Silicon (`arm64-apple-macos`) per [`CHARTER.md`](../CHARTER.md) Pillar 3.

---

## 2. Canonical Identity

| Surface | OwO Macros |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-macros` (Layer 2 standalone input/hotkey daemon) |
| **macOS App & Binary** | `OwO Macros.app/Contents/MacOS/OwOMacros` (off `$PATH`, Developer ID signed + Apple notarized) |
| **Homebrew Cask** | `brew install --cask owo-macros` (`OwO-Workshop/homebrew-owo`) |
| **Bundle ID & HotKey Sig** | `dev.constdecimalserrno.owo-macros` · Carbon HotKey signature `"owo!"` (`0x6F77_6F21`) |
| **CLI, MCP & WebView Surface** | CLI: `owo macros <action>` · MCP: `owo mcp --service macros` (`owo_macros_*`) · WebView: `owo ui macros` (`owo ui macros/setup`) · `OwO Mux` `--surface macros` (shares `.owo-spec/ui-kit/` + `.owo-spec/themes/` with OwO Macros logo) |
| **User Config (`0700` dir / `0600` file)** | `~/.config/owo/macros.toml` (`schemas/v1/macros.schema.json`; migrates legacy `~/.config/owo/hardware.toml` `[macros]`, `~/.config/owo/actions.json`, and `~/.config/uwu/`) |
| **Control Socket (`0700` dir / `0600` sock)** | `~/Library/Application Support/owo/macros/control.sock` (`getpeereid()` + `LOCAL_PEERTOKEN` authenticated `AF_UNIX`) |
| **MCP Wire Prefix** | `owo_macros_*` (via `owo mcp --service macros` with direct `control.sock` fallback when `owod` is absent, Pillar 5 100% Agent-User Action Parity) |
| **Trust Zone** | Zone B1 local runtime (`0` network entitlements) |
| **Platform Target** | `arm64-apple-macos` (Apple Silicon M1–M4+ macOS) exclusively |
| **License** | Apache-2.0 (verbatim 201-line `templates/LICENSE-APACHE-2.0`, No-CLA Inbound = Outbound) |

---

## 3. Architecture & Key Components

### Pure Functional Core + Thin AppKit/Carbon Shell

```text
[OwO Pad / Wooting UwU / Custom Keypad]
   |  (macOS HID -> Carbon HIToolbox RegisterEventHotKey, 0% idle polling)
   v
[OwO Macros.app (OwOMacros, arm64-apple-macos, Zone B1, zero network)]
   |-- core.swift (Pure Functional Core: decide(_ key: Key, _ world: World) -> Effect)
   |     ├── F13 Hop: probe owod.sock / ~/Library/Application Support/owo/mux/control.sock (<= 500 ms)
   |     │     -> owo-ctl/v1 command.invoke (mux.next_attention / mux.cycle_sessions) + direct mux/control.sock fallback
   |     │     -> fallback: ghostty / iterm2 / terminal
   |     └── F16-F18 / macro_1..macro_8: dispatch exactly one of (type | run | script)
   |-- Config: ~/.config/owo/macros.toml (validated vs schemas/v1/macros.schema.json)
   |     └── Auto-migrates legacy hardware.toml [macros], actions.json, and ~/.config/uwu/
   |-- Control Socket: ~/Library/Application Support/owo/macros/control.sock (0600 AF_UNIX)
   |     ├── Read-only tools: status, list_actions, get_profile, permission_status
   |     ├── Permission tools: request_permission, open_permission_settings (in-process TCC)
   |     └── Mutating / exec tools (default allow; opt-in prompt-user via mcp-policy.toml): set_action, remove_action,
   |           set_profile, set_hop_hotkey, run_action -> Micro-Approval Card in `owo ui macros` when opted in
   '-- Lifecycle: SMAppService login item; first run & relaunch -> `owo ui macros --detach`
```

Key architectural components:
1. **Pure Functional Core (`core.swift` + `tests.swift`):**
   - `decide(_ key: Key, _ world: World) -> Effect` is 100% pure and side-effect-free, covering `Hop` (`OwO Mux` first, then `fallback_terminals` cycle) and `Macro` slots (`f16`–`f18`, `macro_1`–`macro_8`), fully unit-tested without spawning windows, processes, or sockets.
2. **Thin AppKit & Carbon Shell (`main.swift`, `icon.swift`):**
   - Zero external dependencies (AppKit, `Carbon.HIToolbox`, `SMAppService` login item) and procedural squircle `.icns` matching [`BRAND-KIT.md`](../BRAND-KIT.md).
   - Zero native settings window and zero `NSStatusItem` menu-bar icon.
   - Single-instance guard cleanly terminates legacy `dev.constdecimalserrno.uwu` (`3-key Claude`) and `dev.constdecimalserrno.owo-helper` (`OwO Helper`) processes so global hotkeys never conflict.
3. **Mandatory Per-Product MCP Surface (`owo_macros_*`, `CHARTER.md` Pillar 5):**
   - Exposes every user capability over `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`~/Library/Application Support/owo/macros/control.sock`), routed via `owo mcp --service macros` (with direct `control.sock` fallback when `owod` is absent) and CLI `owo macros <action>`, governed by `~/.config/owo/mcp-policy.toml` (`services.macros`, Start-Free Default `allow`):
     - **Read-only tools:** `owo_macros_get_status`, `owo_macros_list_actions`, `owo_macros_get_profile`, `owo_macros_permission_status`.
     - **In-Process Permission Contract:** `owo_macros_request_permission` (Accessibility / Automation), `owo_macros_open_permission_settings`.
     - **Mutating & execution tools (default `allow`; opt-in `prompt-user` via `mcp-policy.toml`):** `owo_macros_set_action`, `owo_macros_remove_action`, `owo_macros_set_profile`, `owo_macros_set_hop_hotkey`, `owo_macros_run_action` — execute directly under default `allow`, or stage a 1-click human **Micro-Approval Card** in `owo ui macros` when `prompt-user` is opted in.

---

## 4. Apple Silicon M-Series Performance Design

Per [`policies/apple-silicon-performance.md`](../policies/apple-silicon-performance.md):

- **Native `arm64-apple-macos` Only:** Compiled strictly for Apple Silicon with `-O -whole-module-optimization` and signed + notarized with Developer ID (preventing macOS Accessibility TCC resets across updates).
- **`0%` Idle CPU & Zero Polling:** Uses kernel event-driven Carbon hotkeys (`RegisterEventHotKey`) and `kqueue` config watching with zero background timers or polling loops (`0` idle wakeups).
- **Bounded Hop Probe:** Probes `OwO Mux`'s `control.sock` with a hard ceiling (`mux_probe_timeout_ms`, default `500 ms`, range `50`–`2000 ms`) so `F13` Hop never stalls keyboard focus when `OwO Mux` is not running.
- **Zero Persistent UI Footprint:** No resident WebView, SwiftUI settings window, or Electron process — `owo ui macros` spawns on demand and exits cleanly when closed.

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 and [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Macro Action Config (`macros.toml`)** | Ambiguous action dispatch, shell injection, or symlink/traversal escape via `script` | Schema (`schemas/v1/macros.schema.json`) enforces `additionalProperties: false` and `oneOf` so every slot holds **exactly one** key (`type`, `run`, or `script`). `run` executes explicit argv directly via `execve` (zero `sh -c`). `script` rejects `..` traversal, symlinks, and non-user-owned executables. Zero force unwraps on untrusted JSON/TOML/IPC. |
| **MCP Permissions (`owo_macros_*`)** | Unwanted hotkey rewrites or macro execution when guardrails are enabled | `services.macros` in `mcp-policy.toml` follows the Start-Free Default (`allow`); users can opt into `read-only`, `prompt-user` (staging a 1-click Micro-Approval Card in `owo ui macros`), or `deny` per-service or per-action. |
| **Local IPC (`control.sock`)** | Unauthorized local process triggering macros or mutating bindings | `~/Library/Application Support/owo/macros/control.sock` is created `0600` inside a `0700` non-symlink directory and verifies `getpeereid()` UID + `LOCAL_PEERTOKEN` on every connection. |
| **TCC & Login Item Safety** | Broken Accessibility grants after update, DMG/AppTranslocation login-item registration, dual-instance key fights | Signed + notarized with Developer ID so Accessibility TCC persists cleanly. Refuses to register `SMAppService` login item from `/Volumes/` or `/AppTranslocation/`. Single-instance guard terminates legacy `dev.constdecimalserrno.uwu` and `dev.constdecimalserrno.owo-helper`. Fails closed with explicit permission status when Accessibility is missing. |
| **Zero-Network Core (Zone B1)** | Exfiltration of typed macros or active window titles over the network | Binary holds zero network entitlements (CI-linted). Zero outbound sockets or analytics. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 14)

Normative visual design: [Figma Page 14 — OwO Macros](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-15) (`2` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 2-Tab Layout (`Keymap · Setup`):**
  1. **`Keymap`** — System-wide custom key, global hotkey, and HID intercept mapping (**can map anything**, including `owo-pad`, `wooting-uwu`, and `custom` profiles) + Macro Slot Action Editor.
  2. **`Setup`** — Accessibility / Automation TCC permission status and daemon health.

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/macros.toml` against `schemas/v1/macros.schema.json`, and renders its `owo ui macros` surface using `.owo-spec/tokens/`, `.owo-spec/themes/`, and `.owo-spec/ui-kit/`.
- **With OwO Control (`owo` / `owo ui` / `owo mcp`):**
  - Configuration lives in `~/.config/owo/macros.toml` (`0600`, validated against `.owo-spec/schemas/v1/macros.schema.json`).
  - `owo ui macros` (and `owo ui macros/setup`) serves the OwO Macros configuration, keypad profile, action editor, permission status, and Micro-Approval Cards using `.owo-spec/ui-kit/` + `.owo-spec/themes/` with the OwO Macros logo.
  - `owo mcp --service macros` routes `owo_macros_*` calls over `~/Library/Application Support/owo/macros/control.sock` governed by `~/.config/owo/mcp-policy.toml` (`services.macros`).
- **With OwO Mux:**
  - On `F13` Hop, probes `owod.sock` / `~/Library/Application Support/owo/mux/control.sock` (`<= 500 ms`) and invokes `owo-ctl/v1` `command.invoke` (`mux.next_attention` / `mux.cycle_sessions`, with direct `mux/control.sock` fallback) first, falling back to `fallback_terminals` (`ghostty`, `iterm2`, `terminal`) when Mux is absent.
  - Opens `owo ui macros` as a first-class [Mux webview session](owo-control.md#mux-webview-sessions) over `owo-ui://` (`0600` `AF_UNIX`, 0 TCP ports), and supports `--surface macros` [External App Sessions](owo-mux.md#generic-session-kinds-3-kinds).
- **With OwO Hardware (`OwO-Workshop/owo-hardware`):**
  - Pairs naturally with **OwO Pad**'s locked 4-layer keymap (`F13` Hop on Layer 0 tap; `F16`–`F18` on Layers 1–2), while keeping firmware/Vial EEPROM configuration cleanly separated in `owo ui hardware`. Works identically with **Wooting UwU** or any custom keypad without OwO Hardware installed.
- **With OwO Speak (`OwO-Workshop/owo-speak`):**
  - OwO Pad's Key 0 (`KC_RCTL`, unwrapped zero-lag Talk modifier) pairs directly with OwO Speak for push-to-talk dictation with zero dependency on OwO Macros, completing the 3-key "talk, hop, confirm" desk workflow.
- **With OwO Harness (`OwO-Workshop/owo-harness`):**
  - Any OwO Harness workflow script (`new-ticket.sh`, `new-chat.sh`) can be bound to an `f16`–`f18` or `macro_1`–`macro_8` slot in `~/.config/owo/macros.toml`.

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Hosting USB CDC serial, Vial HID EEPROM flashing, or 3D Digital Twin hardware configuration (owned exclusively by `OwO-Workshop/owo-hardware` and `owo ui hardware`).
- Shipping a native SwiftUI/AppKit settings window or a menu-bar `NSStatusItem` (all settings live in `owo ui macros` and `owo_macros_*`).
- Executing macro `run` commands through a shell (`/bin/sh -c`) or allowing unapproved agent macro execution.
- Supporting Intel (`x86_64`), Linux, or Windows builds.

### Open Architecture Decisions
1. **Service RPC v1 Swift Framing Helper:** Decide whether `OwO Macros` implements the `0600` `AF_UNIX` `control.sock` server directly in pure Swift (`Darwin` sockets + `getpeereid()` + `LOCAL_PEERTOKEN`) or links a tiny `owo-ipc` C-ABI static library from `owo-control`.
2. **Legacy Config Auto-Migration Cutover:** Automatically import `[macros]` from `~/.config/owo/hardware.toml` (and legacy `~/.config/owo/actions.json` / `~/.config/uwu/`) into `~/.config/owo/macros.toml` on first launch with atomic write + non-destructive backup, and define the deprecation window for reading legacy paths.
