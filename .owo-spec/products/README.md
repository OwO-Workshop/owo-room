# The OwO Line - Product Catalog & System Architecture

This directory is the canonical **Product Catalog and Design Document Hub** for every product in **The OwO Line** (`OwO-Workshop`). Every repository, architecture review, and coding agent relies back on `OwO-Workshop/owo-spec` as the master guiding principles, design contracts, visual tokens, and security/performance invariants.

We dogfood [`OwO-Workshop/owo-harness`](https://github.com/OwO-Workshop/owo-harness) (Layer 0) to build every repository in the line, and we keep `CHARTER.md`, `policies/`, `products/`, `protocols/owo-ctl/v1/`, `schemas/`, `tokens/`, `themes/`, `ui-kit/`, `templates/`, `crates/owo-ctl/`, runtime `assets/owo-buddies/`, and `assets/product-icons/` mirrored into each product repo's `.owo-spec/` folder with automated zero-drift CI.

> **Core promise:** Works with any CLI or MCP coding agent - Claude Code, Codex, Antigravity, OpenCode, Goose, Aider, or plain shell scripts. Free and open source forever, zero telemetry, zero vendor lock-in, fail-closed security, and Apple Silicon M-series native performance.

---

## 1. Complete Product Index (Persona Suites, 12 Core Repositories)

Every product in The OwO Line works individually (à-la-carte install, zero forced sibling installs) AND composes cleanly into a cohesive ecosystem when paired. Under the **Mandatory Shared Runtime Core Rule**, `owo-spec` is build-time/dev-time only (never installed by end users), `owo-control` (`owo` CLI / `Formula/owo.rb`) is the one lightweight shared runtime core (`depends_on "owo"` in Homebrew so `owo ui <product>`, `owo config`, `owo mcp`, and Micro-Approval Cards always work out of the box), and every other product is 100% optional and à-la-carte (daemons still run standalone if a user hand-edits `~/.config/owo/*.toml`).

### 3 Persona Suites (Homebrew Meta-Formulae + `owo mcp --profile`)

| Persona Suite | Products | MCP Profile |
|---|---|---|
| **OwO Dev** | `owo-control`, `owo-harness`, `owo-mux`, `owo-speak`, `owo-macros` (composes optionally with à-la-carte `owo-room` for direct P2P calls & terminal co-working) | `owo mcp --profile dev` |
| **OwO Maker** | `owo-maker`, `owo-print`, + official Figma MCP (used directly, no wrapper) | `owo mcp --profile maker` |
| **OwO Hardware** | `owo-hardware-terminal`, `owo-hardware-pad` (`owo ui hardware` / `owo-hw-broker`) | `owo mcp --profile hardware` |
| **OwO Engine** | `owo-engine` (composes optionally with `owo-pixel` for PS1/N64 CLUT textures, `owo-maker` for Blender `.glb` assets, and `owo-mux` for multi-agent + viewport sessions) | `owo mcp --profile engine` |

| Layer | Product | Repository / Path | Role | Platform Target | License | Design Doc |
|---|---|---|---|---|---|---|
| **Hub (Build-Time)** | **OwO Spec** | `OwO-Workshop/owo-spec` | Build-time/dev-time single source of truth: master charter, security & Apple Silicon policies, JSON Schemas (`schemas/v1/`), Brand Kit, design tokens, shared `themes/` (9 presets), local WebView `ui-kit/`, legal templates, and canonical product design docs (mirrored into `.owo-spec/`; never installed by end users) | Docs / Schemas / Themes / UI Kit / Shell (`sync-spec.sh`) | Apache-2.0 | [CHARTER.md](../CHARTER.md) · [README.md](../README.md) |
| **Layer 0 (Dev)** | **OwO Harness** | `OwO-Workshop/owo-harness` | Dogfooded pull-only workflow engine: rules (`AGENTS.md`), guides (`programming`, `voice`, `extensions`), skills (`ticket-runbook`, `/owo`, audits, fuzzing), macros, artifact opener, and `guard.rs` loopback control panel (`owo harness <action>`, `owo ui harness`, `owo mcp --service harness`) | macOS (`aarch64-apple-darwin`) + portable shell/Markdown | MIT | [owo-harness.md](owo-harness.md) |
| **Layer 0 (Dev)** | **OwO Monitor** | `OwO-Workshop/owo-harness` (`tools/monitor/`) | Native Apple Silicon Rust TUI dashboard for CPU/RAM/disk/project size, active agent sessions, per-process network, keep-awake, and plan usage gauges + `statusline.py` (invoked via `owo monitor` / `owo harness <action>`) | `aarch64-apple-darwin` (`libexec/owo-monitor` off `$PATH`) | MIT | [owo-harness.md](owo-harness.md#part-2-owo-monitor) |
| **Layer 1 (Shared Core)** | **OwO Control (`owo` / `owo ui` / `owo mcp`)** | `OwO-Workshop/owo-control` | The one lightweight shared runtime core (`depends_on "owo"` via `Formula/owo.rb`): sole `$PATH` **`bin/owo`** CLI (`owo <service> <action>`, `owo ui`, `owo mcp`, `owo config`, `owo abilities`, `owo health`, `owo update`, `owo daemon`), on-demand local WebView server (`owo ui <surface>` styled by `.owo-spec/ui-kit/` + `.owo-spec/themes/`), `owo-config-core` (`< 5 ms` `kqueue`), zero-network `owo mcp` stdio router (incl. `--profile {dev,maker,hardware}`), optional `launchd` `libexec/owod` hub daemon (`owo-ctl/v1`), `launchd` `libexec/owo-hw-broker`, and 3-zone installer (`libexec/owo-fetch` + offline verifier) — standalone SwiftUI `OwO Control.app` retired | `aarch64-apple-darwin` (`bin/owo` on `$PATH`; `libexec/{owod,owo-hw-broker,owo-fetch}` off `$PATH`, `Formula/owo.rb`) | Apache-2.0 (`owo-config-core`: `MIT OR Apache-2.0`) | [owo-control.md](owo-control.md) |
| **Layer 1 (Dev)** | **OwO Mux** | `OwO-Workshop/owo-mux` | The **one app window** of the headless OwO Line: Apple Silicon Rust/GPUI Metal Agent Cockpit + generic `WKWebView` webview-session host (`owo-ui://` -> `0600` `AF_UNIX`, 0 TCP ports) for parallel local PTY and remote SSH (`tmux -CC`) agent sessions, Sticky Sessions, Collapsible Folders, Right-Click Context Menu, Tickets, Artifacts, and quiet `+` Add-ons handoff (`owo mux <action>`, `owo ui mux`, `owo mcp --service mux`) | `aarch64-apple-darwin` (`OwO Mux.app/Contents/MacOS/owo-mux` off `$PATH`) | Apache-2.0 | [owo-mux.md](owo-mux.md) |
| **Layer 1 (Dev)** | **OwO Buddy** | `OwO-Workshop/owo-mux` + `owo-spec/assets/owo-buddies/` | Clean-room 2-color pixel companion kit (`IconPackId::OwOStandard`, 16 Pincer-family critters on `16x16` logical grid @4x `64x64` Retina, 4 poses x 8 frames, Figma master) | GPUI Metal sprites + SVG/PNG kit | Apache-2.0 | [owo-mux.md](owo-mux.md#part-2-owo-buddy) |
| **Layer 1 (Dev)** | **OwO Speak** | `OwO-Workshop/owo-speak` | Headless daemon (zero settings window, zero menu-bar status item; dictation pill is the one runtime overlay): Apple Silicon zero-network 3-fabric local dictation (`Fn` / Talk key, 120 Hz Metal `o w o` pill) and encrypted dual-stream raw meeting transcription (`Me` AUHAL + `Others` Core Audio Process Taps) with `.owoe` `AES-256-GCM` vaults (`owo speak <action>`, `owo ui speak`, `owo mcp --service speak`) | `aarch64-apple-darwin` macOS 15/26+ (`OwO Speak.app/Contents/MacOS/`, `owo-core.xpc`, `libexec/owo-fetch` off `$PATH`) | Apache-2.0 | [owo-speak.md](owo-speak.md) |
| **Layer 2 (Hardware)** | **OwO Terminal** (`owo-hardware-terminal`) | `OwO-Workshop/owo-hardware` (`hardware/`, `firmware/`, `host/protocol/`) | Physical desk companion (`S1-Audio V3`, built with `owo-maker` + `owo-print`): CNC 6061 aluminum + satin-brass enclosure with `2.41"` `600x450` AMOLED, rear `300 Hz` Foley micro-speaker, coplanar RGB rim, 4-port USB 2.0 hub, and open COBS+CRC16 Wire Protocol v1; controlled via `owo hardware <action>`, `owo ui hardware`, `owo mcp --service hardware` (+ static web fallback; "OwO Studio" retired as a separate product) | `ESP32-S3-WROOM-1-N16R8` MCU + `aarch64-apple-darwin` `libexec/owo-hw-broker` (off `$PATH`) | Apache-2.0 (sw/fw) + CERN-OHL-P-2.0 (hw) | [owo-hardware.md](owo-hardware.md#part-1-owo-terminal-s1-audio-v3) |
| **Layer 2 (Hardware)** | **OwO Pad** (`owo-hardware-pad`) | `OwO-Workshop/owo-hardware` (`hardware/`, `firmware/owo-pad/`) | Physical detachable CNC aluminum/brass `2x1` smooth-top 3-key MX hot-swap keypad (built with `owo-maker` + `owo-print`) that snaps magnetically onto OwO Terminal's 5-pin pogo dock or runs standalone over rear USB-C; controlled via `owo hardware <action>`, `owo ui hardware`, `owo mcp --service hardware` (+ static web fallback) | `RP2040` MCU (QMK + Vial HID) | Apache-2.0 (core) + CERN-OHL-P-2.0 (hw) + GPLv2 QMK `.uf2` notice | [owo-hardware.md](owo-hardware.md#part-2-owo-pad) |
| **Layer 2 (Dev)** | **OwO Macros** | `OwO-Workshop/owo-macros` | Headless daemon (zero settings window, zero menu-bar status item): standalone Apple Silicon global-hotkey + macro daemon (`OwO Macros.app`, Developer ID + notarized, `brew install --cask owo-macros`) turning OwO Pad, Wooting UwU, or custom keypads into one-hand `F13` Hop + `F16`–`F18` / `macro_1`–`macro_8` controls targeting `OwO Mux` first, then iTerm2/Ghostty (`owo macros <action>`, `owo ui macros`, `owo mcp --service macros`, `OwO Mux` `--surface macros`) | `aarch64-apple-darwin` (`OwO Macros.app/Contents/MacOS/OwOMacros` off `$PATH`, Swift/AppKit/Carbon) | Apache-2.0 | [owo-macros.md](owo-macros.md) |
| **Layer 2 (Dev)** | **OwO Room** | `OwO-Workshop/owo-room` | Standalone à-la-carte local-first, zero-cloud direct P2P WebRTC voice, video, screen-share & Phase 3 terminal co-working room daemon (`libexec/owo-roomd`, Charter Pillar 2 exception #4): zero idle ports, mandatory Pillar 5 knocking-room admission, fragment-only `#<payload>` universal join links, `owo://room/join` fail-closed Mux deep link, `OwO Speak` visible auto-REC broadcast, and 3-surface parity (`owo room <action>`, `owo ui room`, `owo mcp --service room` / `owo_room_*`) | Host: `aarch64-apple-darwin` (`libexec/owo-roomd` off `$PATH`) · Guest: ephemeral WebRTC SPA | Apache-2.0 | [owo-room.md](owo-room.md) |
| **Layer 2 (Maker)** | **OwO Maker** | `OwO-Workshop/owo-maker` | Standalone local-only `ADR-0014` CAD/ECAD/Blender/DFM toolkit (`build123d` MCAD, `KiCad 10` `kicad-cli` ECAD, `Blender 5.2.1 LTS` Metal GPU visuals/GLB, offline PCBWay/DFM checks) extracted from `owo-hardware` (`owo maker <action>`, `owo ui maker`, `OwO Mux` `--surface maker`, `owo mcp --service maker`) | `aarch64-apple-darwin` (`libexec/owo-maker` daemon off `$PATH`) | Apache-2.0 | [owo-maker.md](owo-maker.md) |
| **Layer 2 (Maker)** | **OwO Print** | `OwO-Workshop/owo-print` | Lean standalone 100% local, LAN-only 3D printer control (`libexec/owo-printd`), headless slicing wrapper (`OrcaSlicer` / `BambuStudio` CLI via `SlicerBackend`), live bed camera/telemetry WebView (`owo ui print`), CLI (`owo print <action>`), and Pillar 5 MCP (`owo mcp --service print` / `owo_print_*`) targeting Bambu Lab H2C (Vortek multi-hotend) in LAN Only + Developer Mode with fail-closed RFC 1918 IP validation and opt-in `prompt-user` Micro-Approval Cards via `mcp-policy.toml` | `aarch64-apple-darwin` (`libexec/owo-printd` daemon off `$PATH`) | Apache-2.0 | [owo-print.md](owo-print.md) |
| **Layer 2 (Engine)** | **OwO Engine** | `OwO-Workshop/owo-engine` | Standalone local-first all-Rust deterministic fixed-point (zero-float, zero-`i128`) PS1/N64 low-poly 3D game engine & editor (`libexec/owo-engined`), Rhai (`no_float`) 3-layer cake scripting, `SIM`/`RENDER` `.lpak` progressive web streaming, 3-surface parity (`owo engine <action>`, `owo ui engine`, `owo mcp --service engine` / `owo_engine_*` + `owo_engine_play_*`), and live watchable agent editing & play (retiring `owo-gaming` per `TRADEMARK.md`) | Host: `aarch64-apple-darwin` (`libexec/owo-engined` off `$PATH`) · Game export: Web only (`wasm32-unknown-unknown`) | Apache-2.0 | [owo-engine.md](owo-engine.md) |
| **Layer 2 (Pixel)** | **OwO Pixel** | `OwO-Workshop/owo-pixel` | Standalone local-first Aseprite-style pixel art, animation & deterministic PS1/N64 retro texture editor (`libexec/owo-pixeld`), Zero-WASM Canvas2D `owo ui pixel` (strict CSP, zero `'wasm-unsafe-eval'`), pure-integer seeded toroidal noise (8 biome presets), `OwO Engine` `64x64`/`128x128` 4-bit/8-bit CLUT & `OwO Spec` `16x16` Buddy presets, `.opix`/PNG/GIF/JSON/`.aseprite` formats, and `owo_pixel_*` live watchable agent painting with `Cmd+Z` batch undo & Instant Human Takeover Lock | Host: `aarch64-apple-darwin` (`libexec/owo-pixeld` off `$PATH`) · UI: Zero-WASM Canvas2D (`owo ui pixel`) | Apache-2.0 | [owo-pixel.md](owo-pixel.md) |

Supporting org repositories:
- **`OwO-Workshop/homebrew-owo`** (MIT): À-la-carte distribution tap shipping Apple Silicon (`aarch64-apple-darwin`) casks (`owo-mux`, `owo-speak`, `owo-macros`) and formulae (`owo` via `Formula/owo.rb` as the sole `$PATH` CLI `bin/owo` + `libexec/{owod,owo-hw-broker,owo-fetch}` shared runtime core via `depends_on "owo"`, plus off-`$PATH` `libexec/` formulae `owo-harness`, `owo-maker`, `owo-print`) and 3 Persona Suite meta-formulae (**OwO Dev**, **OwO Maker**, **OwO Hardware**) with zero forced sibling installs and zero silent edits to agent configs.
- **`OwO-Workshop/.github`** (MIT): Org profile, community health defaults, and reusable `check-owo-spec.yml` CI drift enforcement.

---

## 2. How Everything Fits Together (System Architecture & Trust Boundaries)

Every product in The OwO Line works standalone with zero lock-in, and upgrades cleanly over narrow, audited interfaces when paired.

```mermaid
flowchart LR
    subgraph HUB["Master Contract Hub (OwO-Workshop/owo-spec)"]
        SPEC["OwO Spec\nCHARTER + policies/ + products/\nschemas/v1/ + tokens/ + themes/ + ui-kit/"]
    end

    subgraph ZONE_A["Trust Zone A: Mutable User Workspace ($OWO_HOME / ~/.owo, mode 0700)"]
        HARNESS["OwO Harness (Layer 0, MIT)\nrules/AGENTS.md + guides/ + skills/ (incl. /owo)\nmacros + artifact.sh + guard.rs"]
        MONITOR["OwO Monitor (Layer 0, MIT)\nlibexec/owo-monitor TUI (via owo monitor) + statusline.py\nreads/writes cache/usage.txt"]
        STATE["Machine-Local State (out of git)\ncredentials/ + secret-access/\nextensions/ + machine.env"]
    end

    subgraph ZONE_B1["Trust Zone B1: Signed Zero-Network Apple Silicon Apps & Daemons (aarch64-apple-darwin)"]
        CONTROL["OwO Control (sole $PATH bin/owo + libexec/owod)\nowo <service> <action> + owo ui + owo-config-core (<5ms kqueue)\nowo-ui:// AF_UNIX or ephemeral 127.0.0.1 token\nZone B3 offline SLSA/Notarized verifier"]
        MCP["Unified owo mcp (~2 MB Rust, sole MCP stdio)\nowo_<service>_<action> + mcp-policy.toml\ngetpeereid + LOCAL_PEERTOKEN + LOCAL_PEERPID"]
        MUX["OwO Mux.app + OwO Buddy (the one app window)\nGPUI Metal + libghostty-vt + Sticky Folders\nWebview sessions (owo-ui:// AF_UNIX, 0 TCP)\n0600 control.sock + Quiet '+' Add-ons"]
        SPEAK["OwO Speak.app + owo-core.xpc (headless daemon)\nZero-net XPC · Fn 120 Hz Metal pill · zero settings UI\n.owoe AES-256-GCM vaults (Keychain/SE)"]
        BROKER["libexec/owo-hw-broker (launchd Rust)\n0% idle unplugged · USB CDC 0x303A + Vial HID"]
        MACROS["OwO Macros.app (headless daemon)\nHeadless Dev ID + Notarized hotkey daemon\nF13 Hop + F16-F18 Macros · zero settings UI"]
        PRINT["OwO Print (libexec/owo-printd · owo print)\nHeadless OrcaSlicer/BambuStudio CLI wrapper\nPinned RFC 1918 LAN TLS ONLY · 0600 control.sock"]
        MAKER["OwO Maker (libexec/owo-maker · owo maker)\nLocal ADR-0014 build123d + KiCad 10 + Blender\nOffline PCBWay/DFM · 0600 control.sock"]
        ENGINE["OwO Engine (libexec/owo-engined · owo engine)\nZero-float fixed-point Rust + Rhai no_float\nWebGPU wasm32 export · 0600 control.sock"]
        PIXEL["OwO Pixel (libexec/owo-pixeld · owo pixel)\nZero-WASM Canvas2D + Integer Toroidal Noise\nCLUT/Buddy presets · 0600 control.sock"]
        ROOM["OwO Room (libexec/owo-roomd · owo room)\nZero idle ports · Zero cloud · Knocking Room\nEphemeral P2P HTTPS/WSS · 0600 control.sock"]
    end

    subgraph ZONE_B2["Trust Zone B2: Ephemeral Sandboxed Fetcher (Zero TCC)"]
        FETCH["libexec/owo-fetch (network.client ONLY)\nAllowlisted TLS 1.3 or --from-file .owo-pkg"]
    end

    subgraph ZONE_C["Trust Zone C: Static Web Hardware Fallback (Strict CSP)"]
        HWWEB["owo-hardware host/web/ (GitHub Pages)\nPublic demo & non-Mac fallback for owo ui hardware\nWebSerial + Vial WebHID + 3D Twin"]
    end

    subgraph ZONE_D["Trust Zone D: 100% FOSS Open Desk Hardware MCUs & LAN Fabrication Peripherals"]
        TERM["OwO Terminal S1-Audio V3\nESP32-S3 + 2.41 AMOLED + 300 Hz Audio\n6x RGB + 4-port USB 2.0 Hub"]
        PAD["OwO Pad (2x1 3-Key)\nRP2040 QMK/Vial + MX Hot-Swap\n5-pin Magnetic Pogo / USB-C"]
        PRINTER["LAN 3D Printer (Bambu Lab H2C / Klipper)\nLAN Only + Dev Mode (Pinned RFC 1918)\nTLS MQTT :8883 · FTPS :990 · Local Camera"]
    end

    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> HARNESS
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> CONTROL
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> MUX
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> SPEAK
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> TERM
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> MACROS
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> PRINT
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> MAKER
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> ENGINE
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> PIXEL
    SPEC -. "sync-spec.sh -> .owo-spec/ (zero drift CI)" .-> ROOM

    CONTROL -- "Zone B2 fetch -> Zone B3 verify" --> FETCH
    CONTROL -. "<5ms kqueue ~/.config/owo/*.toml" .-> MUX
    CONTROL -. "<5ms kqueue ~/.config/owo/*.toml" .-> SPEAK
    CONTROL -- "owo-ui:// AF_UNIX (in Mux) / 127.0.0.1 (browser)" --> MUX
    CONTROL -- "IOKit Serial / Vial HID" --> BROKER
    CONTROL -- "IOKit Vial HID (0xFF60/61)" --> PAD
    MUX -. "Mux Cmd-, & Quiet '+' -> owo ui <surface>" .-> CONTROL

    MCP -- "AF_UNIX 0600 + opt-in PTY-ancestry guard" --> MUX
    MCP -- "AF_UNIX 0600 (default allow; opt-in Touch ID)" --> SPEAK
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> BROKER
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> MACROS
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> PRINT
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> MAKER
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> ENGINE
    MCP -- "AF_UNIX 0600 (default allow; takeover lock)" --> PIXEL
    MCP -- "AF_UNIX 0600 (default allow; opt-in prompt-user)" --> ROOM
    MCP -- "owo_harness_* (default allow; opt-in prompt-user)" --> HARNESS
    SPEAK -. "state.watch speak.runtime / control.sock\n(mandatory visible REC broadcast)" .-> ROOM
    ROOM -. "owo://room/join confirm sheet +\nPhase 3 approved PTY co-working" .-> MUX
    MAKER -. "local .step/.stl exports" .-> PRINT
    MAKER -. "local Blender .glb assets" .-> ENGINE
    PIXEL -. "64x64 / 128x128 CLUT PNG + JSON" .-> ENGINE
    PRINT -- "Pinned RFC 1918 TLS ONLY\n(MQTT :8883 / FTPS :990 / Camera)" --> PRINTER

    HARNESS -- "owo-ctl/v1 / 0600 control.sock IPC\n(sessions create / artifact open)" --> MUX
    MONITOR -. "read-only 6-col TSV\n(cache/usage.txt)" .-> MUX
    HARNESS -. "dogfooding loop builds\nevery OwO repo" .-> SPEC

    SPEAK -. "opt-in 0600 control.sock (getpeereid)\nTranscripts tab (zero plaintext on disk)" .-> MUX
    MACROS -- "Hop: owo-ctl/v1 / control.sock first\n(fallback: iTerm2/Ghostty)" --> MUX
    MUX -. "opt-in [terminal_bridge]" .-> BROKER
    BROKER -- "USB CDC Wire v1\n(COBS + CRC16, VID 0x303A)" --> TERM
    HWWEB -. "demo / non-Mac recovery" .-> TERM
    PAD -- "5-pin Magnetic Pogo\n(resistive POGO_DOCK_ID)" --> TERM
    PAD -- "USB HID (F13 / F16-F18 /\nRight Ctrl / Return)" --> MACROS
    PAD -. "Talk key (KC_RCTL / Fn)\nlocal dictation trigger" .-> SPEAK
```

### Trust Boundary Rules

0. **Mandatory Per-Product MCP, Three Settings Surfaces & 100% Agent-User Action Parity (`CHARTER.md` Pillar 5):**
   - Every OwO product's settings and configuration are accessible through **three equal surfaces**: **MCP** (`owo_<service>_*`), **standalone WebView** (`owo ui <surface>[/<path>]` in a hardened `127.0.0.1` loopback tab), and as an **`OwO Mux` Session** (`owo-ui://` over `0600` `AF_UNIX`, 0 TCP ports, including click-through from `--surface`-targeted External App Sessions). All WebView and Mux Session surfaces share The OwO Line's visual identity (`.owo-spec/tokens/`, `.owo-spec/themes/`, `.owo-spec/ui-kit/`) while displaying each product's own logo ([normative contract](owo-control.md#3a-owo-ui-launcher-contract-normative)).
   - Every OwO product MUST expose its own local `0600` `AF_UNIX` `AbilityManifest` / **Service RPC v1** surface (`owo_control_*` / `owo_config_*`, `owo_mux_*`, `owo_speak_*`, `owo_hardware_*`, `owo_macros_*`, `owo_print_*`, `owo_maker_*`, `owo_engine_*`, `owo_pixel_*`, `owo_room_*`, `owo_harness_*`), routed through **`owo mcp`** (`owo mcp`, `owo mcp --service <product>`, `owo mcp --profile {dev,maker,hardware,engine}`) as the sole user-facing MCP stdio entry point (with direct `control.sock` fallback when `owod` is absent). All user CLI commands dispatch through the sole `$PATH` **`owo`** CLI (`owo <service> <action>`); see [`products/owo-control.md` §3b](owo-control.md#3b-one-cli-dynamic-dispatch-cold-start-fallback--libexec-layout-normative).
   - Anything a human user can do in an OwO product MUST be invokable by an agent via MCP through the exact same core command layer — zero GUI-only capabilities.
   - **Start-Free Default (`allow`) + Opt-In `mcp-policy.toml`:** When `~/.config/owo/mcp-policy.toml` is absent or minimal (`{ "schema_version": 1 }`), every service and action resolves to **`allow`** with zero approval prompts. Users who want guardrails can opt into per-service tiers (`read-only`, `prompt-user`, `deny`), per-action rules, named profiles, or opt-in hardening knobs (`require_touch_id`, `deny_pty_descendants`, `immutable_via_mcp`) in `mcp-policy.toml`. When a rule resolves to `prompt-user`, the service stages the exact diff/action (including live bed camera frame, temps, and Vortek/AMS mapping for `OwO Print`) into a 1-click human **Micro-Approval Card** (`owo ui` / `OwO Mux` `WKWebView`) or macOS Touch ID confirmation. Existing malformed, symlinked, or group/world-writable `mcp-policy.toml` files still fail closed to `deny` (Pillar 2).
1. **Zero-Network OwO Core & 3-Zone Installer Separation (Zones B1 / B2 / B3):**
   - **Zone B1 (Runtime Apps & Daemons):** `OwO Mux.app`, `OwO Speak.app` / `owo-core.xpc`, `OwO Macros.app`, `bin/owo` (`owo <service> <action>`, `owo ui`, `owo mcp`), `libexec/owod`, and `libexec/owo-hw-broker` hold UI, TCC grants, and encrypted vaults with **zero network entitlements** (CI-linted). The sole network activity during normal use comes from user-launched coding agents, shells, or SSH sessions running *inside* an `OwO Mux` PTY — plus `OwO Print`'s strictly scoped **LAN-only local-hardware peripheral boundary** (TLS exclusively to user-pinned RFC 1918 / link-local printer IPs; zero internet, zero Bambu Cloud, public IPs rejected fail-closed) and `OwO Room`'s strictly scoped **User-Initiated Direct P2P Session Boundary** (Charter Pillar 2 exception #4: zero idle ports, zero cloud/SaaS/telemetry, mandatory Pillar 5 knocking-room admission, and strict separation of the local `owo ui room` control plane from `owo-roomd`'s ephemeral guest HTTPS/WSS plane).
   - **Zone B2 (`libexec/owo-fetch`):** Ephemeral, App-Sandboxed one-shot downloader holding `com.apple.security.network.client` **only** (zero Microphone, zero Accessibility, zero Keychain, zero home-dir access), fetching from allowlisted TLS 1.3 origins or importing local air-gapped `.owo-pkg` bundles (`--from-file`).
   - **Zone B3 (Offline Verifier):** Zero-network fail-closed verifier validating pinned SHA-256, SLSA Sigstore `.sigstore.json`, Developer ID Team ID, dual-stapled Apple notarization, and zero-network entitlements lint before atomic `rename(2)`.
2. **3-Zone Config/Vault Layout & Encrypted `.owoe` Rest Storage:**
   - Non-secret declarative config lives in `~/.config/owo/{owo,mux,speak,hardware,macros,print,maker,engine,pixel,room,harness,mcp-policy}.toml` (`0700`/`0600`, validated against `schemas/v1/*.schema.json`). Sensitive user data (`OwO Speak` transcripts, personal `dictionary.owoe`, `snippets.owoe`, and any opt-in retained audio) lives exclusively in `~/Library/Application Support/owo/speak/vault/` encrypted at rest with versioned `.owoe` `AES-256-GCM` ARMv8 hardware crypto + macOS Keychain / Secure Enclave (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), zeroized in RAM on drop, and Keychain-first crypto-shredded (`SecItemDelete`) on Tier-2 `--purge-data` uninstall.
   - OpenSSH `ControlPath` sockets live strictly in per-user `$DARWIN_USER_TEMP_DIR/owo-ssh/` (`0700`), never world-writable `/tmp`.
   - Cross-product transcript access (`OwO Mux` optional `Transcripts` tab <- `OwO Speak`) flows strictly through an opt-in, `getpeereid()`/`LOCAL_PEERTOKEN`-authenticated `0600` Unix socket (`~/Library/Application Support/owo/speak/control.sock`).
3. **Unified Local-WebView UI & Anti-Everything-App Guardrail:**
   - **Headless Line, 1 App Window (`OwO Mux.app`):** Strictly the Agent Cockpit plus generic `WKWebView` webview sessions (`owo-ui://` -> `0600` `AF_UNIX`, **0 TCP ports**), keeping its standard macOS app menu bar. `OwO Speak` (`owo-core.xpc` + floating `Fn` 120 Hz Metal pill, the one runtime overlay) and `OwO Macros` (`arm64` global-hotkey daemon) are headless: zero settings windows, zero menu-bar status items.
   - **Every Product's Config / Inspector / Approval UI = On-Demand Local WebView (`owo ui <surface>` / `/owo` skill):** Styled by `.owo-spec/ui-kit/` + `.owo-spec/themes/`, opening as an `OwO Mux` webview session (`owo-ui://` `AF_UNIX`) OR a browser tab (ephemeral `127.0.0.1` + 32-hex `X-OwO-Token` + `ui_guard.rs`, auto-exits on close), per the [`owo ui` launcher contract](owo-control.md#3a-owo-ui-launcher-contract-normative). Standalone SwiftUI `OwO Control.app` is retired; global config, installer/updates, hardware configuration (`owo ui hardware`), and unified `owo mcp` live outside `OwO Mux.app` in `bin/owo` (`Formula/owo.rb`).
4. **Zone A (`$OWO_HOME`, user-mutable) never merges into Zone B1 (signed `.app` bundles):**
   - `OwO Mux.app`, `OwO Speak.app`, and `OwO Macros.app` are Developer-ID-signed, Apple-notarized native bundles. `OwO Harness` is a `0.16 MiB` pull-only git clone (`$OWO_HOME/harness/`) iterated daily via `git pull`.
   - Zone B1 apps never auto-execute hooks from `$OWO_HOME/extensions/`, never source `$OWO_HOME/machine.env` with a shell, never read `$OWO_HOME/credentials/` or `secret-access/`, and never silently modify agent configs (`~/.claude`, `~/.codex`, `~/.gemini`).
5. **Zone B1 (Host) <-> Zone D (100% FOSS MCU Hardware, `ADR-0014`):**
   - All hardware MCAD/ECAD/3D work uses 100% local FOSS Apple Silicon tooling (`build123d` + `KiCad 10` `kicad-cli` + `Blender 5.2.1 LTS`, zero Autodesk Fusion/EAGLE/cloud URNs).
   - All OwO Terminal runtime traffic runs over native USB CDC (`VID 0x303A`, Hub Port 2) exclusively owned by `owo-hw-broker` on macOS, using canonical COBS framing, `CRC-16/CCITT-FALSE`, and a `4096`-byte raw frame cap. Destructive commands (`system.factory_wipe`, `espflash`, Vial EEPROM writes) remain 100% agent-invokable via MCP under `mcp-policy.toml` (Start-Free Default `allow`; opt-in `prompt-user` stages a 1-click human Micro-Approval Card or macOS Touch ID confirmation).
   - Hub Port 3 (`CP2102N`, `VID 0x10C4`) is strictly isolated for flashing/recovery; Hub Port 4 (`Mill-Max 829` magnetic pogo dock) stays at `0.00 V` until firmware verifies OwO Pad's resistive `10 kΩ` `POGO_DOCK_ID` inside the `1.35-1.95 V` ADC window (`ADR-0012`).
6. **Zone C (`owo-hardware` `host/web/` static fallback) has zero backend and zero third-party runtime fetches:**
   - Static files only, strict Content-Security-Policy (`connect-src 'none'`), self-hosted subsetted OFL webfonts (`< 30 kB`), zero GitHub API fetches, and WebSerial / WebHID access requested solely on explicit user click.

---

## 3. Ownership & Governance Matrix

**Guiding rule:** Product definitions, architecture contracts, security/performance policies, visual tokens, and legal templates live in `OwO-Workshop/owo-spec`. Implementation code, tests, hardware CAD/ECAD, and releases live in their dedicated product repos. Every repo is built by dogfooding `OwO-Workshop/owo-harness`.

| Concern | Single Source of Truth | Enforced By |
|---|---|---|
| **Six Non-Negotiable Pillars & Target Matrix** | `owo-spec/CHARTER.md` | `.owo-spec/` zero-drift CI (`check-owo-spec.yml`) |
| **Security-to-a-Fault Invariants** | `owo-spec/policies/security.md` | CodeQL, `clippy -D warnings`, `cargo audit`, `npm audit`, `ADR-0002` privacy gate |
| **Apple Silicon Performance & SIMD/ASM Gate** | `owo-spec/policies/apple-silicon-performance.md` | `macos-15` CI, `-C target-cpu=apple-m1`, committed microbenchmarks + scalar equivalence tests |
| **Product Catalog & Design Docs** | `owo-spec/products/` (`README.md`, `owo-harness.md`, `owo-control.md`, `owo-mux.md`, `owo-speak.md`, `owo-hardware.md`, `owo-macros.md`, `owo-maker.md`, `owo-print.md`, `owo-engine.md`, `owo-pixel.md`, `owo-room.md`) | Synced into every repo's `.owo-spec/products/` via `scripts/sync-spec.sh` |
| **Unified Config & Policy Schemas** | `owo-spec/schemas/v1/` (`owo`, `mux`, `speak`, `hardware`, `macros`, `print`, `maker`, `harness`, `mcp-policy`, `component-manifest` JSON Schema Draft 2020-12) | Synced into `.owo-spec/schemas/v1/`; validated in CI and enforced by `owo-config-core` |
| **Color, State, Theme, UI Kit, Icons & Buddy Tokens** | `owo-spec/tokens/`, `owo-spec/themes/` (9 presets), `owo-spec/ui-kit/`, `BRAND-KIT.md`, `assets/owo-buddies/`, `assets/product-icons/` | Automated theme parity (`check-themes.py`), `<30 kB` font & zero-URL gates, 2-color sprite invariant & product-icon manifest/SVG/PNG tests |
| **Legal & Governance Templates** | `owo-spec/templates/` (Apache-2.0, MIT, No-CLA `CONTRIBUTING.md`, `SECURITY.md`, `TRADEMARK.md`) | Verbatim byte-equality check in CI |
| **Day-to-Day Engineering Workflow (Dogfooding)** | `OwO-Workshop/owo-harness` (`rules/AGENTS.md`, `skills/ticket-runbook/`, `guides/`) | TDD (`RULE-030`), 1 agent per worktree (`RULE-034`), clean-slate audits (`RULE-018`) |

---

## 4. Shared Technical Identity & Cross-Product Seams

| Seam | Canonical Contract | Producers | Consumers |
|---|---|---|---|
| **Unified Config Hub** | `~/.config/owo/{owo,mux,speak,hardware,macros,print,maker,engine,pixel,room,harness}.toml` (`0700`/`0600`, `schemas/v1/*.schema.json`) | User / `owo` / `owo ui <product>` | Every installed OwO product via `owo-config-core` (`< 5 ms` `kqueue`) |
| **On-Demand Local WebView Seam** | `owo ui <product>` + `.owo-spec/{ui-kit,themes}/` (`owo-ui://` `0600` `AF_UNIX` in Mux, or ephemeral `127.0.0.1` + 32-hex `X-OwO-Token` in browser) | `owo ui` / `/owo` agent skill | `OwO Mux.app` (webview session) or any standalone browser ([contract](owo-control.md#3a-owo-ui-launcher-contract-normative)) |
| **Unified MCP Policy & Per-Product Service RPC v1** | `~/.config/owo/mcp-policy.toml` (`0600`, default `allow` when absent; fail-closed to `deny` on malformed/symlinked/`0o022` file) + `owo_<service>_<action>` (**100% Agent-User Action Parity**, `CHARTER.md` Pillar 5: `owo_control_*` / `owo_config_*`, `owo_mux_*`, `owo_speak_*`, `owo_hardware_*`, `owo_macros_*`, `owo_print_*`, `owo_maker_*`, `owo_engine_*`, `owo_pixel_*`, `owo_room_*`, `owo_harness_*`) | Every OwO product (`0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1) + `owo ui approve` | Unified `owo mcp` / `owo mcp --service <service>` / `owo mcp --profile {dev,maker,hardware,engine}` (with direct `control.sock` fallback when `owod` is absent) — Start-Free Default `allow`, with opt-in `read-only` / `prompt-user` Micro-Approval Cards / `deny` |
| **Harness root** | `$OWO_HOME` (`$OWO_HOME` -> `~/.owo` -> `~/context` fallback -> `~/.owo`) | `owo-harness/tools/lib/owo-home.sh` | `owo-harness`, `libexec/owo-monitor`, `statusline.py`, `owo-mux` (read-only) |
| **Usage telemetry TSV** | `$OWO_HOME/cache/usage.txt` (`epoch\t5h%\t5h_reset\t7d%\t7d_reset\tpace`) | `statusline.py` | `libexec/owo-monitor`, `owo-mux` (optional read-only pill) |
| **Mux control IPC** | `~/Library/Application Support/owo/mux/control.sock` (`0700`/`0600`, `getpeereid()` + `LOCAL_PEERTOKEN` + `LOCAL_PEERPID`) | `OwO Mux.app` | `owo mux <action>`, `owo mcp --service mux`, `OwO Macros.app`, `owo-harness` macros/artifacts |
| **Speak encrypted vault & IPC** | `~/Library/Application Support/owo/speak/{vault/{dictionary.owoe,snippets.owoe,transcripts/},control.sock}` (`AES-256-GCM`, Keychain `WhenUnlockedThisDeviceOnly`, `0600` IPC) | `OwO Speak.app` / `owo-core.xpc` | `OwO Mux.app` (optional read-only `Transcripts` tab), `owo speak <action>`, `owo mcp --service speak` (Start-Free Default `allow`; opt-in `prompt-user` / `require_touch_id`) |
| **Hardware broker & Wire v1** | `~/Library/Application Support/owo/hardware/broker.sock` (`launchd` `0%` idle) + COBS + `CRC-16/CCITT-FALSE` (`VID 0x303A`) | `libexec/owo-hw-broker` / `OwO Terminal` (`ESP32-S3`) | `owo hardware <action>`, `owo ui hardware`, `owo mcp --service hardware`, `OwO Mux` (opt-in bridge), static web fallback (`host/web/`) |
| **Macros control IPC** | `~/Library/Application Support/owo/macros/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) | `OwO Macros.app` | `owo macros <action>`, `owo ui macros`, `owo mcp --service macros`, `OwO Mux` (`--surface macros`) |
| **Maker CAD/ECAD/DFM IPC** | `~/Library/Application Support/owo/maker/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) | `libexec/owo-maker` | `owo maker <action>`, `owo ui maker`, `owo mcp --service maker` / `--profile maker`, `OwO Mux` (`--surface maker`), `OwO Print` (`.step`/`.stl` exports) |
| **Print daemon & LAN peripheral IPC** | `~/Library/Application Support/owo/print/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) + pinned RFC 1918 TLS (`MQTT :8883`, `FTPS :990`, local camera) | `libexec/owo-printd` | `owo print <action>`, `owo ui print`, `owo mcp --service print` / `--profile maker`, `OwO Mux` WebView, `OwO Maker` (`build123d` outputs) |
| **Engine daemon & agent play IPC** | `~/Library/Application Support/owo/engine/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) + `owo_engine_*` / `owo_engine_play_*` | `libexec/owo-engined` | `owo engine <action>`, `owo ui engine`, `owo mcp --service engine` / `--profile engine`, `OwO Mux` (`--surface engine` / Docked Metal Stage), `OwO Maker` (Blender `.glb` assets), `OwO Pixel` (CLUT textures) |
| **Pixel daemon & live painting IPC** | `~/Library/Application Support/owo/pixel/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) + `owo_pixel_*` | `libexec/owo-pixeld` | `owo pixel <action>`, `owo ui pixel` (Zero-WASM Canvas2D), `owo mcp --service pixel`, `OwO Mux` (`--surface pixel`), `OwO Engine` (`64x64`/`128x128` CLUT exports) |
| **Room daemon & direct P2P session IPC** | `~/Library/Application Support/owo/room/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) + `owo_room_*` + ephemeral session HTTPS/WSS plane (zero idle ports) | `libexec/owo-roomd` | `owo room <action>`, `owo ui room`, `owo mcp --service room`, `OwO Mux` (`--surface room`, `owo://room/join`, Phase 3 co-working), `OwO Speak` (`state.watch` `speak.runtime` / `speak/control.sock` REC broadcast) |
| **SSH ControlPath sockets** | `$DARWIN_USER_TEMP_DIR/owo-ssh/` (`0700`, non-symlink; never `/tmp`) | `OwO Mux.app` | Remote SSH `tmux -CC` sessions |
| **Shared Themes & 6-State Vocabulary** | `owo-spec/themes/themes.json` (9 presets, `owo_brass` default) + `idle`/`thinking`/`working`/`happy`/`alert`/`sleeping` | `owo-spec/themes/` & `tokens/` | Every product (`OwO Mux`, `owo ui` WebViews, `OwO Speak` pill, `OwO Monitor`, `OwO Terminal`, `owo-hardware` static web fallback) |

---

## 5. Product Design Documents

Read the detailed design document for each product family:

1. [**OwO Harness & OwO Monitor**](owo-harness.md) - Layer 0 dogfooded rules, skills, tools, browser control panel, `$OWO_HOME` contract, and native Apple Silicon TUI telemetry dashboard.
2. [**OwO Control & Unified CLI (`owo` / `owo ui` / `owo mcp`)**](owo-control.md) - Layer 1 Control Plane: sole `$PATH` `bin/owo` CLI (`owo <service> <action>`) + on-demand `owo ui <surface>` local WebView server (`.owo-spec/ui-kit/` + `.owo-spec/themes/`, `owo-ui://` `AF_UNIX` in Mux or ephemeral `127.0.0.1` token in browser), `owo-config-core` (`< 5 ms` `kqueue` hot reload), unified zero-network `owo mcp` router, optional `launchd` `libexec/owod` hub + `libexec/owo-hw-broker`, and 3-zone verified installer (`libexec/owo-fetch`) + Tier-2 crypto-shred uninstall (standalone SwiftUI `OwO Control.app` retired).
3. [**OwO Mux & OwO Buddy**](owo-mux.md) - Layer 1 **one app window**: Apple Silicon Rust/GPUI Metal Agent Cockpit + generic `WKWebView` webview-session host (`owo-ui://` `0600` `AF_UNIX`, 0 TCP ports), Sticky Sessions + Collapsible Folders, `libghostty-vt`, remote SSH `tmux -CC`, `LOCAL_PEERPID` PTY-ancestry guard, shared `.owo-spec/themes/`, and 16-character 2-color Pincer-family sprite kit.
4. [**OwO Speak**](owo-speak.md) - Layer 1 headless daemon (zero settings window): Apple Silicon (macOS 15/26+) zero-network 3-fabric local dictation (`Fn` / Talk key, 120 Hz Metal pill) and encrypted dual-stream raw meeting transcription (`Me` / `Others`, `.owoe` `AES-256-GCM` vaults, opt-in `control.sock`; controlled via `owo speak <action>`, `owo ui speak`, `owo mcp --service speak`).
5. [**OwO Hardware (Terminal & Pad)**](owo-hardware.md) - Layer 2 physical desk products umbrella (`owo-hardware-terminal`, `owo-hardware-pad`), built with `owo-maker` + `owo-print`, controlled via `owo hardware <action>`, `owo ui hardware`, and `owo mcp --service hardware` (+ static web demo/recovery fallback; "OwO Studio" retired as a separate product) backed by `libexec/owo-hw-broker`.
6. [**OwO Macros**](owo-macros.md) - Layer 2 standalone headless Apple Silicon global-hotkey + macro daemon (`OwO Macros.app`, `OwO-Workshop/owo-macros`, `brew install --cask owo-macros`): `F13` Hop (`OwO Mux` first via `owo-ctl/v1` / `mux/control.sock`, then iTerm2/Ghostty), `F16`–`F18` / `macro_1`–`macro_8` actions, keypad profiles (`owo-pad`, `wooting-uwu`, `custom`), and 3-surface config (`owo macros <action>`, `owo mcp --service macros`, `owo ui macros`, `OwO Mux` `--surface macros`).
7. [**OwO Maker**](owo-maker.md) - Layer 2 standalone local-only `ADR-0014` CAD/ECAD/Blender/DFM toolkit (`OwO-Workshop/owo-maker`, `libexec/owo-maker` daemon, `build123d` MCAD, `KiCad 10` `kicad-cli` ECAD, `Blender 5.2.1 LTS` Metal GPU visuals/GLB, offline PCBWay/DFM checks) with `owo maker <action>`, `owo ui maker`, `OwO Mux` `--surface maker`, and `owo mcp --service maker`.
8. [**OwO Print**](owo-print.md) - Layer 2 lean standalone 100% local, LAN-only 3D printer control (`libexec/owo-printd`, `owo print <action>`), headless slicing wrapper (`OrcaSlicer` / `BambuStudio` CLI via `SlicerBackend`), live bed camera/telemetry WebView (`owo ui print`), and Pillar 5 MCP (`owo mcp --service print` / `owo_print_*`) targeting Bambu Lab H2C (Vortek multi-hotend) in LAN Only + Developer Mode with fail-closed RFC 1918 IP validation and opt-in `prompt-user` Micro-Approval Cards via `mcp-policy.toml`.
9. [**OwO Engine**](owo-engine.md) - Layer 2 standalone local-first deterministic fixed-point (zero-float, zero-`i128`) PS1/N64 low-poly 3D Rust game engine & editor (`OwO-Workshop/owo-engine`, `libexec/owo-engined`, `owo engine <action>`, `owo ui engine`, `owo mcp --service engine` / `owo_engine_*` + `owo_engine_play_*`), Rhai (`no_float`) 3-layer cake scripting, `SIM`/`RENDER` `.lpak` progressive web streaming, web-only `wasm32-unknown-unknown` game export, 4-tier testing contract, and SxS 4-biome dogfood title (retiring `owo-gaming` per `TRADEMARK.md`).
10. [**OwO Pixel**](owo-pixel.md) - Layer 2 standalone local-first Aseprite-style pixel art, animation & deterministic PS1/N64 retro texture editor (`OwO-Workshop/owo-pixel`, `libexec/owo-pixeld`, `owo pixel <action>`, `owo ui pixel`, `owo mcp --service pixel` / `owo_pixel_*`), Zero-WASM Canvas2D strict CSP (zero `'wasm-unsafe-eval'`), pure-integer seeded toroidal noise (8 biome presets), `OwO Engine` `64x64`/`128x128` 4-bit/8-bit CLUT & `OwO Spec` `16x16` Buddy presets, `.opix`/PNG/GIF/JSON/`.aseprite` formats, and live watchable agent painting with `Cmd+Z` batch undo & Instant Human Takeover Lock.
11. [**OwO Room**](owo-room.md) - Layer 2 (Dev) standalone à-la-carte local-first, zero-cloud direct P2P WebRTC voice, video, screen-share & Phase 3 terminal co-working room daemon (`OwO-Workshop/owo-room`, `libexec/owo-roomd`, `owo room <action>`, `owo ui room`, `owo mcp --service room` / `owo_room_*`), Pillar 2 exception #4 with zero idle ports, mandatory Pillar 5 knocking-room admission, fragment-only `#<payload>` universal join links (`https://owoworkshop.dev/room/<id>#<payload>`), fail-closed `owo://room/join` deep link, `funnel|serve|lan|custom` ingress modes, Keychain-only BYO TURN, and mandatory visible `OwO Speak` auto-REC broadcast.
