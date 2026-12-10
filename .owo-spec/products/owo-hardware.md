# Product Design Document: OwO Hardware (Terminal & Pad)

**OwO Terminal** (`owo-hardware-terminal`) and **OwO Pad** (`owo-hardware-pad`) form the **Layer 2 Physical Products umbrella** (`OwO-Workshop/owo-hardware`) of **The OwO Line** and the **OwO Hardware** persona suite (`owo mcp --profile hardware`). Together they deliver physical desk presence and tactile one-hand input — while strictly preserving the **Host (`aarch64-apple-darwin`) vs MCU (`ESP32-S3` / `RP2040`)** boundary. Hardware configuration is simply **`owo ui hardware`** (with a static web demo/recovery fallback in `host/web/`), not a separate "OwO Studio" product. Generic local CAD/ECAD/Blender/DFM tooling lives in standalone [**OwO Maker**](owo-maker.md) (`OwO-Workshop/owo-maker`), which `owo-hardware` uses alongside [**OwO Print**](owo-print.md) to build and verify its physical designs. Global macOS hotkey and macro routing lives in standalone [**OwO Macros**](owo-macros.md) (`OwO-Workshop/owo-macros`, `owo ui macros`).

---

## 1. Product Description

### OwO Terminal (`S1-Audio V3`)
An open-source CNC bead-blasted matte-black 6061 aluminum and satin-brass desktop AI companion (`78.0 x 67.0 x 50.0 mm`). It houses a flush `2.41"` `600x450` 4:3 AMOLED on a `35.0°` ramp, a factory-sealed rear-firing `300 Hz` micro-speaker behind a CNC micro-dot grille, a coplanar `Z = 4.5-6.7 mm` smoky polycarbonate Ambient RGB rim, an integrated 4-port USB 2.0 hub, and an `ESP32-S3` MCU speaking an open USB CDC Wire Protocol v1 — controlled on macOS via `owo hardware <action>`, `owo ui hardware`, and `owo mcp --service hardware` backed by `libexec/owo-hw-broker` (legacy Node `@owo-workshop/mcp` is deprecated / non-Mac fallback only). Zero exterior buttons, dials, tally LEDs, touchscreens, or wall power bricks.

### OwO Pad
A matching CNC aluminum and satin-brass `2x1` smooth-top 3-key hot-swap mechanical keypad (`78.0 x 40.0 x 20.0 mm`) running `RP2040` + QMK/Vial WebHID. It snaps flush onto the front of OwO Terminal via a zero-cable 5-pin magnetic pogo dock (forming a `78.0 x 107.0 x 50.0 mm` monolith with a continuous coplanar RGB light bar) or detaches anywhere on the desk over its own rear USB-C port.

### Hardware Configuration Surface (`owo ui hardware` + Static Web Demo Fallback)
*(Note: "OwO Studio" is retired as a separate product; hardware configuration is `owo-hardware`'s standard 3-surface UI alongside `owo_hardware_*` MCP and `OwO Mux` `--surface hardware`.)*
- **On-Demand Local WebView via [`owo ui hardware`](owo-control.md#3a-owo-ui-launcher-contract-normative) (Primary on Apple Silicon macOS):**
  - A hardware configuration and inspection bundle built in this repo and served by `owo-control` across three canonical routes: **`terminal`**, **`pad`**, and **`viewer`** (`owo ui hardware/viewer`). Styled by `.owo-spec/ui-kit/` + `.owo-spec/themes/` and backed by `owo-hw-broker` (`IOKit` Serial `VID 0x303A` Hub Port 2 + `IOKit` Vial HID `0xFF60/0x61`), opening as an `OwO Mux` webview session (`owo-ui://` -> `0600` `AF_UNIX`, **0 TCP ports**; `WKWebView` has no WebHID, so the page reaches the Pad through `owo-hw-broker` Vial HID) or in a loopback browser tab (`127.0.0.1` + 32-hex `X-OwO-Token` + `ui_guard.rs`).
  - Unifies **OwO Pad** 4-layer keymaps, live AMOLED/RGB/Foley controls, interactive **Hardware Viewer (`owo ui hardware/viewer`)** (KiCad 10 schematics, real-CAD & component-granular `.glb` 3D models exported via `owo-maker` / **Blender 5.2.1 LTS**, and exploded/blowout views), and Micro-Approval-gated `espflash` recovery with zero Chrome WebSerial/WebHID popups and zero separate SwiftUI `.app`. Global macOS hotkey/macro bindings (`F13` Hop, `F16`–`F18` Macros) live in standalone [**OwO Macros**](owo-macros.md) (`owo ui macros`).
- **Static Web Fallback (`host/web/`):** Zero-install static web configurator (GitHub Pages) with WebSerial, Vial WebHID, `esptool-js`, and Three.js 3D Digital Twin (strict CSP, zero external font/GitHub API fetches) serving as the public interactive demo and non-Mac recovery fallback.

### Who It Is For
- Developers who want ambient visual/audio agent status on their desk, tactile 3-key dictation/hop/confirm control, and open-source hardware they can inspect, flash, re-key, or fabricate themselves (`$113.43` Terminal / `$44.36` Pad @ qty 10-25; `$86.50` / `$30.72` @ qty 100).

### What It Is NOT
- **Not a generic CAD/ECAD/Blender tool repo:** Generic local `ADR-0014` design & DFM MCPs (`build123d`, `KiCad 10`, `Blender`, PCBWay/DFM) live in standalone [**OwO Maker**](owo-maker.md) (`OwO-Workshop/owo-maker`). `owo-hardware` holds the physical product designs (`hardware/`, `firmware/`) built *with* `owo-maker` + `owo-print`, with zero Autodesk Fusion 360, zero EAGLE, and zero cloud URNs.
- **Not a cloud IoT gadget:** No companion cloud account, no phone-home, no on-device HTTP server or Wi-Fi captive portal (`ADR-0004`). Optional Wi-Fi stays off unless explicitly configured.
- **Not a separate hardware configurator app:** Hardware configuration runs on demand via open-source `owo ui hardware` (backed by `owo-hw-broker`, with `host/web/` as public demo / non-Mac recovery fallback); OS-level global hotkeys and macros live in standalone [`OwO-Workshop/owo-macros`](owo-macros.md) (`owo ui macros`).
- **Not locked to Claude Code or Wooting:** Works with any MCP/CLI agent (via `owo hardware <action>` and `owo mcp --service hardware` backed by `libexec/owo-hw-broker` on macOS), pairs natively with OwO Pad, and keeps Hub Port 1 rear USB-C 100% compatible with Wooting UwU Stealth or any USB-C peripheral.

---

## 2. Canonical Identity

| Surface | OwO Terminal (`owo-hardware-terminal`) | OwO Pad (`owo-hardware-pad`) | Hardware UI (`owo ui hardware` + `host/web/` fallback) |
|---|---|---|---|
| **GitHub Repo & Path** | `OwO-Workshop/owo-hardware` (`hardware/`, `firmware/`, `host/protocol/`, `host/mcp/`) | `OwO-Workshop/owo-hardware` (`hardware/`, `firmware/owo-pad/`) | `OwO-Workshop/owo-hardware` (`host/web/`) |
| **Package / Binary** | CLI: `owo hardware <action>` · MCP: `owo mcp --service hardware` (`owo_hardware_*`) · Daemon (off `$PATH`): `libexec/owo-hw-broker` (native `arm64` Rust primary on macOS); `@owo-workshop/protocol`; legacy Node `@owo-workshop/mcp` *(deprecated / non-Mac fallback only)* | QMK/Vial `.uf2` firmware | `owo ui hardware` (local WebView) + `@owo-workshop/web` (static demo/fallback) |
| **Bundle ID / Signature** | `dev.constdecimalserrno.owo-hw-broker` | USB `VID 0x1209` (`pid.codes` PID) | `owo ui hardware` (`.owo-spec/ui-kit/`, zero `.app`) |
| **Config / Env** | `~/.config/owo/hardware.toml` (`schemas/v1/hardware.schema.json`), `OWO_SERIAL_PORT`, `OWO_RESPONSE_TIMEOUT_MS` | `~/.config/owo/hardware.toml` (`[pad]`) + onboard EEPROM via Vial HID | `owo-hw-broker` IOKit (`owo ui hardware`) / browser local state (web demo) |
| **Transport** | Native USB CDC-ACM (`VID 0x303A`, Port 2) + `CP2102N` UART0 (`VID 0x10C4`, Port 3) | 5-pin Magnetic Pogo (Port 4) or Rear USB-C (USB HID / Vial WebHID) | `owo-ui://` `AF_UNIX` / `127.0.0.1` (`owo ui hardware`) or WebSerial + Vial WebHID (Chromium fallback) |
| **License** | Apache-2.0 (sw/fw) + CERN-OHL-P-2.0 (hw) | Apache-2.0 (core) + CERN-OHL-P-2.0 (hw) + GPLv2 QMK `.uf2` notice | Apache-2.0 (+ OFL-1.1 self-hosted fonts) |

> **Standalone Sibling Product:** Global macOS hotkey & macro routing (**OwO Macros**, `OwO Macros.app`, `dev.constdecimalserrno.owo-macros`, `~/.config/owo/macros.toml`) lives in [`OwO-Workshop/owo-macros`](owo-macros.md).

---

## 3. Architecture & Key Components

### Hardware & Host Topology

```text
Host Apple Silicon Mac (USB-C, single power + data cable, <= 1.15 A worst case)
 └─ OwO Terminal S1-Audio V3 (78 x 67 x 50 mm, Single Motherboard 70 x 48 mm)
     └─ Microchip USB2514B-AEZC (4-Port USB 2.0 Hub, CFG_SEL=00, NON_REM=00)
         ├─ Port 1 -> Rear USB-C (GCT USB4105 + TPS2553DBVR + USBLC6-2SC6) -> Wooting UwU / peripheral
         ├─ Port 2 -> ESP32-S3-WROOM-1-N16R8 Native USB (CDC Wire Protocol v1 / WebSerial / JTAG)
         ├─ Port 3 -> Silicon Labs CP2102N-A02-GQFN24R -> UART0 + DTR/RTS Unbrickable Auto-Reset
         └─ Port 4 -> Front 5-Pin Magnetic Pogo (Mill-Max 829-22-005 @ Z=10.17 mm, TPS2553DBVR gated by POGO_DOCK_ID ADC)
                      └─ OwO Pad (78 x 40 x 20 mm, Mill-Max 399-10-105 flat gold targets + Rear USB-C)
                          ├─ RP2040 + GD25Q16ESIGR + TPS2116DRLR power mux + TS3USB221ARSER USB mux
                          ├─ 3x 5-pin Kailh MX hot-swap + Cherry MX2A-G1NA (TTC Silent BW V2 compatible) + XDA PBT
                          └─ 7x dual-side SK6812MINI-E RGB (<= 148.2 mA cap, coplanar Z = 4.5-6.7 mm)
```

### Part 1: OwO Terminal (`S1-Audio V3`)
- **Mechanical & PCBs (`hardware/`, `ADR-0011`, `ADR-0012`):** CNC 6061-T6 matte-black anodized shell (`6x` flank ribs, `35.0°` display ramp, rear hex micro-dot grille), `3.5 mm` C36000 satin-brass weighted skirt with milled `Mill-Max 829` tail-relief and `-X` ESP32-S3 RF relief pockets, `2.2 mm` smoky polycarbonate Diffuser Rim (`Z = 4.5-6.7 mm`), and 4-layer Matte Black LPI + ENIG `2U"` Single Motherboard (`70.0 x 48.0 x 1.6 mm`).
- **Subsystems (`firmware/components/{owo_core,owo_drivers}`, `firmware/main/app_main.c`):**
  - **Display:** `2.41"` `600x450` `RM690B0` QSPI AMOLED (`BOE B024JMV-N50-6DP0` / `AB-J240-A800R`), double-buffered RGB565 in 8 MB Octal PSRAM (`GPIO35-37` strictly `NC`), targeting 60 FPS avatars & Status Cards.
  - **Rear Audio (`V3`):** `MAX98357AETE+T` (`6 dB`, `1.61 W` `0%` clip) behind a 3rd `TPS2553DBVR` soft-start switch (keeping upstream unswitched VBUS `<= 9.1 uF` USB-compliant) driving factory-sealed `Same Sky CES-693118-34L200` (`F0 = 300 Hz`) with a mandatory firmware `300 Hz` 2nd-order Butterworth HPF.
  - **Ambient RGB:** `6x SK6812MINI-E` via `SN74LV1T34DBVR` level shifter driven by ESP32-S3 RMT with a hard software current cap (`<= 150-200 mA`, default `180 mA`).
  - **Wire Protocol v1 (`docs/PROTOCOL.md`, `host/protocol/`):** Canonical COBS framing (`0x00` delimiter, `4096` B max raw frame), `CRC-16/CCITT-FALSE` (`0x1021`, init `0xFFFF`), 4 frame types (`COMMAND`, `BINARY_PIXEL`, `RESPONSE`, `EVENT`), 14 permanent error codes, supporting `hello`, `device.info`, `avatar.set`, `anim.play`, `foley.play`, `card.show`/`card.clear`, `frame.push`, `rgb.set`, `asset.*`, `config.*`, `telemetry.state` (`20-30 Hz` subscribed only), and `system.factory_wipe`.
- **Native Hardware Broker & Mandatory MCP Surface (`libexec/owo-hw-broker` + `owo_hardware_*`, `CHARTER.md` Pillar 5):** On Apple Silicon macOS, the `launchd` socket-activated Rust **`libexec/owo-hw-broker`** (off `$PATH`, `0%` idle CPU/RAM when unplugged) holds exclusive ownership of USB CDC Port 2 (`VID 0x303A`) and IOKit Vial HID (`0xFF60/0x61`), eliminating `/dev/cu.usbmodem*` serial lock collisions and the `60-90 MB` RSS per-agent cost of the deprecated Node.js `@owo-workshop/mcp` non-Mac fallback. Enforces **100% Agent-User Action Parity** over `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (via [`owo mcp --service hardware`](owo-control.md) / `owo mcp --profile hardware` and CLI `owo hardware <action>`, with direct `broker.sock` fallback when `owod` is absent): follows the Start-Free Default (`allow`), with opt-in `prompt-user` Micro-Approval Cards via `mcp-policy.toml` for destructive actions (`system.factory_wipe`, `espflash`, Vial EEPROM keymap writes).

### Part 1.5: Built With `OwO Maker` + `OwO Print` (`ADR-0014`)
`OwO Terminal` and `OwO Pad` mechanical enclosures, 4-layer `90 Ω` PCBs, `.glb` Digital Twin assets, and prototype prints are built using standalone [**OwO Maker**](owo-maker.md) (`build123d` + `KiCad 10` `kicad-cli` + `Blender 5.2.1 LTS` + offline PCBWay/DFM) and [**OwO Print**](owo-print.md) — superseding legacy Autodesk Fusion 360 / EAGLE (`ADR-0005`), with zero cloud URNs, `±0.001 mm` Rev A `.step` regression tests, and `OCCT .intersect() == 0` docked assembly interference checks (`#31`). Generic CAD/ECAD/Blender/DFM MCP tooling is owned by `OwO-Workshop/owo-maker`, not `owo-hardware`.

### Part 2: OwO Pad
- **Dual-Mode Hardware (`ADR-0011`, `ADR-0012`):** Co-leveled PCB (`Z = 7.30-8.90 mm`) matching Terminal's Z-datum so `Mill-Max 399-10-105-10-008000` flat gold targets mate directly at `Z_pogo = 10.17 mm` with zero riser PCBs. Captive blind `Ø8x3 mm` N52 magnets + bolted `1018` steel keeper (`~1.39 kgf` net retention, zero pull-out). `TI TPS2116DRLR` (USB-C priority, true reverse-current blocking) + `TI TS3USB221ARSER` arbitrate docked vs detached USB-C safely.
- **Locked Conflict-Free 4-Layer "Talk / Hop / Confirm" Keymap (`firmware/owo-pad/`, `TERM-04`):**
  - **Layer 0 (`LAYER_BASE`):** Left = `KC_RCTL` *(unwrapped zero-lag Talk modifier)* · Middle = `LT(LAYER_MACROS, KC_F13)` *(Tap = Hop)* · Right = `LT(LAYER_RGB, KC_ENT)` *(Tap = Confirm)*.
  - **Layer 1 (`LAYER_MACROS`, Hold Middle):** Left = `KC_F16` (Macro 1) · Right = `KC_F17` (Macro 2).
  - **Layer 2 (`LAYER_RGB`, Hold Right):** Left = `KC_F18` (Macro 3) · Middle = `LT(LAYER_UTILITY, RGB_MOD)`.
  - **Layer 3 (`LAYER_UTILITY`, Hold Right -> Hold Middle):** Left = `QK_BOOT` · Right = `EE_CLR`.

### Part 3: Hardware Configurator & Interactive Viewer Surface (`owo ui hardware` & `host/web/` Fallback)
- **Primary (`owo ui hardware`):** Served on demand by `owo-control` (inside `OwO Mux` or a hardened loopback browser tab) and backed by `owo-hw-broker`, exposing canonical routes **`terminal`**, **`pad`**, and **`viewer`** (`owo ui hardware/viewer`).
- **Static SPA Fallback (`host/web/src/`):** Built with Vite + TypeScript strict mode (`serial-adapter.ts`, `terminal-controller.ts`, `pad-controller.ts`, `flasher.ts`, `digital-twin.ts`, `amoled-canvas.ts`, `foley-audio-preview.ts`, `twin-state.ts`) for public demos and non-Mac recovery.
- **3D Digital Twin:** Real-time 60 FPS Three.js scene driven by the actual COBS+CRC16 Wire Protocol v1 codec (`VirtualOwoTerminal` in offline mode, live WebSerial/WebHID + `telemetry.state` when plugged in), showing live AMOLED canvas texture, coplanar glowing Diffuser Rim, Foley acoustic ripples, physical keycap `3.6 mm` travel, and magnetic dock/undock animation.
- **Self-Hosted Fonts:** Bundles subsetted OFL-1.1 `Space Grotesk` + `JetBrains Mono` `.woff2` files (`< 30 kB` budget) with license notices and zero Google Fonts / CDN calls.

#### Interactive Hardware Viewer (`owo ui hardware/viewer`)
- **Dual-Mode Parity:** The `viewer` route runs identically inside `OwO Mux.app`'s `WKWebView` (`owo-ui://` -> `0600` `AF_UNIX`, 0 TCP ports, strict CSP) and in the standalone static web app (`host/web/` / ephemeral loopback fallback), driven by the same declarative **`ViewerStateV1`** contract ([`schemas/v1/hardware-viewer-state.schema.json`](../schemas/v1/hardware-viewer-state.schema.json), registered in [`schemas/v1/hardware.schema.json`](../schemas/v1/hardware.schema.json)).
- **3 Viewer Modes:** `3d` (interactive 3D CAD/PCB inspection), `schematic` (vector KiCad 10 hierarchical SVG schematic inspection with pan/zoom/designator highlighting), and `split` (synchronized 3D + schematic side-by-side inspection).
- **Real-CAD + Component-Granular GLB Asset Contract:** Bundles offline-exported `.glb` assets in two variants (`real_cad` for exterior CNC shell/brass/diffuser/AMOLED fidelity, and `component_granular` with per-IC/connector/sub-assembly node IDs for blowout and selection) alongside vector KiCad 10 `.svg` sheets, all verified under `owo-control`'s `ui_hardware_bundle.rs` SHA-256 manifest budget (`<= 4 MiB/file`, `<= 16 MiB` total, `<= 256` files).
- **4 Blowout Modes:** `assembled` (nominal docked/assembled geometry), `cutaway` (cross-section/shell transparency for internal inspection), `full_blowout` (full mechanical + PCB + diffuser + weighted-base explosion along deterministic axes), and `pcb_ic_blowout` (component-granular PCB & IC lift-off), parameterized by normalized `factor` in `0.0..1.0` and `show_cables` boolean.
- **State-Driven Agent Control (`hardware.viewer_*` AbilityManifest):** All 8 viewer commands are **read-only / non-destructive UI state** (`risk_tier: "read"` / everyday allow — **no Pillar 5 Micro-Approval gate**). Agents mutate declarative `ViewerStateV1` via `command.invoke` -> `owod` `StateTable` (`service_id: "hardware"`, `key: "viewer_state"`), and the WebView syncs via `OwOUI.call` / `BroadcastChannel("owo-state")` and acknowledges `applied_revision` (zero WebSockets, zero arbitrary JS eval per [`policies/security.md` §9](../policies/security.md#9-web-on-demand-local-webview-owo-ui--artifact-hardening)):

| Ability (`AbilityManifest`) | Input Contract | Output Contract |
|---|---|---|
| `hardware.viewer_get_state` | `{}` | Current `ViewerStateV1` snapshot (`schema_version`, `revision`, `applied_revision`, `mode`, `model`, `camera`, `blowout`, `selection`, `schematic`) |
| `hardware.viewer_set_view` | `{ mode: "3d" \| "schematic" \| "split", model?: { asset_id, variant, revision_tag? } }` | Updated `ViewerStateV1` with incremented `revision` |
| `hardware.viewer_set_camera` | Preset `{ preset }` OR explicit `{ position: [x,y,z], target: [x,y,z], fov }` OR spherical `{ azimuth_deg, elevation_deg, distance_mm, target: [x,y,z] }` | Updated `ViewerStateV1` with incremented `revision` |
| `hardware.viewer_set_blowout` | `{ mode: "assembled" \| "cutaway" \| "full_blowout" \| "pcb_ic_blowout", factor: 0.0..1.0, show_cables: bool }` | Updated `ViewerStateV1` with incremented `revision` |
| `hardware.viewer_select_parts` | `{ selected?: string[], isolated?: string[], hidden?: string[], xray?: string[] }` | Updated `ViewerStateV1` with incremented `revision` |
| `hardware.viewer_set_schematic` | `{ board: "terminal" \| "pad", sheet: string, zoom: number, pan: { x, y }, highlight_designators: string[] }` | Updated `ViewerStateV1` with incremented `revision` |
| `hardware.viewer_reset` | `{}` | Reset default `ViewerStateV1` (`mode: "3d"`, `blowout: assembled / 0.0`, cleared selections) with incremented `revision` |
| `hardware.viewer_capture_screenshot` | `{ width?: 1..8192, height?: 1..8192, wait_for_revision?: int }` | `{ path, width, height, revision, sha256 }` (`$defs.screenshotResult`) — writes a `0600` PNG strictly inside `0700` `~/Library/Caches/owo/hardware/viewer-screenshots/` (or delegates to `owo-mux` window capture); **zero base64 image payloads** over `owod.sock` or `ui_http.rs` per [`SPEC.md` §7](../protocols/owo-ctl/v1/SPEC.md#7-control-plane-vs-data-plane-boundary-normative) |

---

## 4. Apple Silicon Host vs MCU Firmware Performance Design

This repository spans two explicit execution domains locked in [`CHARTER.md`](../CHARTER.md) §2:

### Apple Silicon Host (`aarch64-apple-darwin`)
- **Hardware Configurator (`owo ui hardware`) & `libexec/owo-hw-broker`:** IOKit Serial (`0x303A`) + Vial HID (`0xFF60/0x61`) run in `launchd` socket-activated `libexec/owo-hw-broker` (off `$PATH`, `0%` CPU, `0 MB` RAM when unplugged), feeding `owo hardware <action>`, on-demand `owo ui hardware` WebViews, and `~2 MB` / `< 5 ms` `owo mcp --service hardware` (superseding the deprecated `60-90 MB` RSS per-agent Node.js `@owo-workshop/mcp` non-Mac fallback).
- **Static Web Fallback (`host/web/`):** Public demo and non-Mac recovery fallback running at 60 FPS on WebGL (Three.js) with zero server round-trips, zero external fonts, and zero GitHub API calls; `telemetry.state` streams at `20-30 Hz` only while subscribed (`0` overhead when disconnected).

### Desk Hardware MCUs (`ESP32-S3` & `RP2040`)
- **OwO Terminal (`ESP32-S3-WROOM-1-N16R8`):** Non-blocking DMA everywhere - QSPI DMA for `600x450` RGB565 double-buffered AMOLED refresh (60 FPS), I2S DMA with real-time `300 Hz` biquad HPF for zero-underrun Foley playback, and hardware RMT peripheral for deterministic `SK6812MINI-E` timing. Host unit test suite builds and runs under ASan + UBSan (`make -C firmware test`) for both `terminal_v3` and `waveshare_241` targets.
- **OwO Pad (`RP2040`):** Deterministic QMK 1000 Hz USB HID key scan with zero-wrapper `KC_RCTL` on Key 0 for instant push-to-talk latency, plus `VialRGB` capped at brightness `<= 85` (`<= 148.2 mA`).

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **5-Pin Magnetic Pogo Dock (`ADR-0012`)** | Exposed live 5V pins shorting on paperclips, keys, or metallic bezels | Terminal Port 4 `TPS2553DBVR` has a `10 kΩ` hardware pull-down (`0.00 V` during boot/reset). Firmware energizes 5V **only** when debounced median-of-3 `POGO_DOCK_ID_ADC` sits cleanly inside `1.35-1.95 V` (undocked `> 2.8 V` -> OFF; dead short `< 0.5 V` -> REJECTED). |
| **USB Wire Protocol v1 & Firmware** | Malformed serial bytes crashing MCU, accidental flash wipe, or stray reset on connect | Canonical COBS + `CRC-16/CCITT-FALSE` + strict `4096` B frame cap; malformed frames return structured NACK and resync cleanly. `system.factory_wipe` requires exact `"confirm":"FACTORY_WIPE"` (`ERR_CONFIRMATION_REQUIRED`). Host auto-discovery strictly targets `VID 0x303A` (Port 2) and skips `CP2102N` `VID 0x10C4` (Port 3) so DTR/RTS auto-reset never fires during normal use. |
| **Static Web Fallback (`host/web/`)** | XSS, CDN supply-chain compromise, drive-by serial/HID access | Strict CSP (`default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'none'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'`). Zero third-party runtime fetches. WebSerial/WebHID permissions requested only on explicit click. |
| **TypeScript & Supply Chain** | Unvalidated MCP/WebSerial payloads, vulnerable packages | `"strict": true` + `"noUncheckedIndexedAccess": true`, runtime schema validation on all MCP/serial inputs, committed `package-lock.json`, `npm ci`, `npm audit --omit=dev`, and GitHub Pages deploys strictly via SHA-pinned manual `workflow_dispatch`. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 13)

Normative visual design: [Figma Page 13 — OwO Hardware](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-14) (`3` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 3-Tab Layout (`OwO Terminal · OwO Pad · Firmware`):**
  1. **`OwO Terminal`** — AMOLED 6-State preview, SK6812MINI-E RGB rim sync, and I2S audio / Foley configuration.
  2. **`OwO Pad`** — 3-key hot-swap RP2040 / Vial keymap & layer configuration.
  3. **`Firmware`** — Clean standard firmware update controls for both **OwO Terminal** (`ESP32-S3`) and **OwO Pad** (`RP2040`) — **no scary red lock button**.

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/hardware.toml` against `schemas/v1/hardware.schema.json` and `ViewerStateV1` against `schemas/v1/hardware-viewer-state.schema.json`, and harmonizes `host/protocol/src/constants.ts`, firmware avatar accents, and `host/web/` CSS custom properties with `.owo-spec/tokens/`, `.owo-spec/themes/`, and `.owo-spec/ui-kit/`.
- **With OwO Control & Unified `owo mcp`:** `owo ui hardware` renders the hardware configurator (IOKit Serial + Vial HID + OwO Pad 4-layer keymaps + 3D Digital Twin) inside `OwO Mux` or a standalone browser via `libexec/owo-hw-broker`, while `libexec/owo-hw-broker` multiplexes USB CDC Port 2 (`VID 0x303A`) for `owo hardware <action>`, `owo ui hardware`, `OwO Mux`, and `owo mcp --service hardware` (`owo_hardware_*` / `--profile hardware`).
- **With OwO Maker & OwO Print:** Mechanical enclosures, PCBs, and `.glb` Digital Twin renders are built using standalone [**OwO Maker**](owo-maker.md) (`build123d` + `KiCad 10` + `Blender` + offline DFM) and prototyped with [**OwO Print**](owo-print.md).
- **With OwO Macros (`OwO-Workshop/owo-macros`):** OwO Pad's locked 4-layer keymap (`F13` Hop on Layer 0 tap; `F16`–`F18` on Layers 1–2) pairs directly with standalone [**OwO Macros**](owo-macros.md) (`~/.config/owo/macros.toml`, `owo ui macros`, `owo_macros_*`) for OS-level global hotkeys and agent hopping; OwO Terminal, OwO Pad Talk/Confirm keys, and `owo ui hardware` all work 100% without OwO Macros.
- **With OwO Mux:**
  - **OwO Mux -> OwO Terminal (`MUX-06`):** Optional opt-in bridge sends aggregate session state via `owo-hw-broker` (`broker.sock`) to OwO Terminal over USB CDC Wire Protocol v1 (`avatar.set`, `foley.play`, `rgb.set`).
- **With OwO Speak:** OwO Pad's Key 0 (`KC_RCTL`, unwrapped zero-lag Talk modifier) pairs directly with **OwO Speak** (and system dictation) for push-to-talk / hands-free local voice prompting with zero dependency on OwO Macros.
- **With Any External Agent (`owo_hardware_*`):** `owo mcp --service hardware` (backed by `owo-hw-broker` on macOS) gives Claude Code, Antigravity, Codex, OpenCode, Cursor, Windsurf, Zed, or Goose **100% Agent-User Action Parity** over OwO Terminal and OwO Pad (Start-Free Default `allow`; opt-in `prompt-user` Micro-Approval Cards in `mcp-policy.toml` for destructive resets, firmware flashes, and Vial EEPROM writes) with zero dependency on OwO Mux or OwO Harness.

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Using Autodesk Fusion 360, Autodesk EAGLE, or any cloud-tethered proprietary CAD/ECAD toolchain (`ADR-0014`).
- Hosting an on-device HTTP server or captive Wi-Fi portal on `ESP32-S3` or `RP2040` (`ADR-0004`).
- Adding physical buttons, rotary encoders, touchscreens, tally LEDs, or wall power bricks to OwO Terminal (`ADR-0002`, `ADR-0011`).
- Absorbing OS-level macOS global hotkeys or macro execution into `owo-hardware` (owned exclusively by standalone [`OwO-Workshop/owo-macros`](owo-macros.md) and `owo ui macros` per `ADR-0013`).

### Open Architecture Decisions
1. **Official `pid.codes` USB PID Registration (`TERM-05`):** Replace temporary OwO Pad PID `0x0002` under `VID 0x1209` with a permanently assigned `pid.codes` PID atomically across `keyboard.json`, `vial.json`, `host/protocol`, `OwO Control` IOKit filters, `host/web/` WebHID filters, and docs.
2. **Legacy `@owo-workshop/mcp` Retirement Timeline:** Retire or freeze the Node.js `@owo-workshop/mcp` bridge once native `owo-hw-broker` + `owo mcp` reaches v1.0 parity on Apple Silicon macOS.
3. **Future `v2` Articulated `OwO Arm` Extensibility:** Keep `telemetry.state` JSON fields extensible for future articulated hardware bodies without breaking `v1` `S1-Audio V3` Wire Protocol framing or the `build123d` / Blender Digital Twin contract.
