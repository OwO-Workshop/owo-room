# Product Design Document: OwO Print

**OwO Print** is a **Layer 2** local-hardware fabrication tool in **The OwO Line** (`OwO-Workshop/owo-print`). It provides 100% local, LAN-only 3D printer control, headless slicing orchestration (`OrcaSlicer` / `BambuStudio` CLI), live camera and telemetry inspection (`owo ui print`), and full Pillar 5 MCP parity (`owo_print_*`) built exclusively for Apple Silicon M-series Macs (`aarch64-apple-darwin`), targeting **Bambu Lab H2C (Vortek multi-hotend)** in **LAN Only + Developer Mode** and extensible to other Bambu Lab and Klipper printers.

---

## 1. Product Description

### OwO Print (`owo print <action>` + `libexec/owo-printd` + `owo ui print`)
A native Apple Silicon Rust local daemon (**`libexec/owo-printd`**, off `$PATH`) controlled via the unified **`owo print <action>`** CLI, **`owo mcp --service print`**, and **`owo ui print`** that bridges CAD/mesh outputs directly to LAN-attached 3D printers without touching a cloud service:
- **Strictly LAN-Only Local-Hardware Peripheral Control:** Connects exclusively over TLS to pinned **RFC 1918** (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) or IPv4 link-local (`169.254.0.0/16`, excluding cloud metadata endpoints `169.254.169.254` IMDS and `169.254.170.2` AWS ECS task metadata) printer IPs (`MQTT :8883`, `FTPS :990`, local camera stream). **Zero internet access, zero Bambu Cloud, zero remote relays — public IPs, cloud metadata endpoints, unpinned hostnames, and loopback spoofs are rejected fail-closed.**
- **Headless Slicing Wrapper (`SlicerBackend` Trait):** Wraps local installations of **`OrcaSlicer`** or **`BambuStudio` CLI** behind a clean `SlicerBackend` trait (explicitly **NOT** writing a slicer or toolpath engine from scratch). Invokes slicer binaries directly with explicit argv arrays (zero shell interpolation), validates input/output paths against traversal and symlinks, and extracts sliced `.gcode.3mf` estimates (filament grams, print time, Vortek hotend / AMS slot map, plate count).
- **Multi-Printer Extensibility (`PrinterBackend` Trait):** First-class support for **Bambu Lab H2C** with **Vortek multi-hotend** and AMS filament mapping in LAN Only + Developer Mode, with a clean `PrinterBackend` trait enabling additional Bambu Lab (`X1C`, `P1S`, `A1`) and Klipper/Moonraker printers over LAN.
- **On-Demand Local WebView Dashboard (`owo ui print`) & Three-Surface Settings:** Styled by `.owo-spec/ui-kit/` + `.owo-spec/themes/` (9 shared presets, default `owo_brass`, `< 30 kB` self-hosted OFL fonts, zero external URLs) while displaying **OwO Print's own logo** — opens per the [`owo ui` launcher contract](owo-control.md#3a-owo-ui-launcher-contract-normative) across all three equal settings/control surfaces: **MCP** (`owo_print_*`), **standalone WebView** (`127.0.0.1` + 32-hex `X-OwO-Token`), or as an **`OwO Mux` Session** (`owo-ui://` -> `0600` `AF_UNIX`, 0 TCP ports). Displays live bed camera frames, nozzle/bed/chamber temperatures, Vortek hotend & AMS slot status, job progress, and opt-in 1-click **Physical Safety Micro-Approval Cards** (when `prompt-user` is configured in `mcp-policy.toml`).
- **Mandatory Per-Product MCP & Opt-In Physical Safety Gate (`CHARTER.md` Pillar 5):** Exposes 23 `owo_print_*` tools over `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`~/Library/Application Support/owo/print/control.sock`), routed via `owo mcp --service print` / `owo mcp --profile maker` (with direct `control.sock` fallback when `owod` is absent). Follows the Start-Free Default (`allow` when `mcp-policy.toml` is absent); users who want human confirmation before physical printer or plate-gate actions (`owo_print_upload_and_start_print`, `owo_print_pause_print`, `owo_print_resume_print`, `owo_print_stop_print`, `owo_print_set_temps`, `owo_print_set_chamber_light`, `owo_print_set_speed_profile`, `owo_print_send_gcode`, `owo_print_queue_start_next`, `owo_print_queue_confirm_plate_cleared`) opt into `prompt-user` in `~/.config/owo/mcp-policy.toml`, staging a 1-click human Micro-Approval Card showing the live bed camera frame, current/target temperatures, and Vortek/AMS filament mapping.

### Who It Is For
- Apple Silicon hardware engineers and makers running Bambu Lab H2C (or other LAN-only Bambu/Klipper printers) alongside coding and CAD agents ([`OwO Maker`](owo-maker.md) / `build123d` / `OwO Mux` / official Figma MCP) who want fast, scriptable, agent-inspectable local slicing and printing with zero cloud tethering and hard physical safety gates.

### What It Is NOT
- **Not a slicer from scratch:** Never re-implements mesh slicing, support generation, or G-code path planning; strictly wraps local `OrcaSlicer` / `BambuStudio` CLI binaries behind `SlicerBackend`.
- **Not a Bambu Cloud client or remote internet service:** Zero Bambu Cloud login, zero MQTT cloud brokers, zero internet egress, zero remote print-from-anywhere relay.
- **Not a hardcoded approval lockbox:** Follows the Start-Free Default (`allow` when `mcp-policy.toml` is absent) while preserving LAN-only IP pinning, Keychain-only Access Codes, and opt-in `prompt-user` Micro-Approval Cards (with live bed camera frame) whenever the user configures `services.print` in `mcp-policy.toml`.
- **Not a standalone desktop `.app` or Electron shell:** Zero separate GUI `.app`; interactive camera/telemetry dashboards and approval cards render on demand via `owo ui print`.

---

## 2. Canonical Identity

| Surface | OwO Print |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-print` (Layer 2 local-hardware fabrication) |
| **CLI & Daemon** | CLI: `owo print <action>` (via `bin/owo`) · Daemon (off `$PATH`): `libexec/owo-printd` (local LAN printer & camera daemon) |
| **WebView Surface** | `owo ui print` (on-demand `.owo-spec/ui-kit/` + `.owo-spec/themes/` dashboard & Physical Safety Micro-Approval Cards; zero standalone `.app`) |
| **Trust Zone** | Zone B1 local runtime with **strictly scoped LAN-only local-hardware peripheral boundary** (TLS to pinned RFC 1918 / link-local printer IPs ONLY; zero internet) |
| **User Config (`0700` dir / `0600` file, non-secret)** | `~/.config/owo/print.toml` (`schemas/v1/print.schema.json`: printer profiles, pinned LAN IPs, serials, models, slicer CLI paths/profiles; **zero `access_code` or secrets in TOML**) |
| **Credential Storage** | macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, zero iCloud sync, zero plaintext on disk) for Bambu LAN Access Codes and printer TLS pins |
| **Control Socket (`0700` dir / `0600` sock)** | `~/Library/Application Support/owo/print/control.sock` (`getpeereid()` + `LOCAL_PEERTOKEN` authenticated `AF_UNIX`) |
| **MCP Wire Prefix** | `owo_print_*` (via `owo mcp --service print` / `owo mcp --profile maker` with direct `control.sock` fallback when `owod` is absent, Pillar 5 100% Agent-User Action Parity) |
| **Environment Variables** | `OWO_PRINT_*` |
| **Platform Target** | `aarch64-apple-darwin` (Apple Silicon M1-M4+ macOS) exclusively |
| **License** | Apache-2.0 (verbatim 201-line `templates/LICENSE-APACHE-2.0`, No-CLA Inbound = Outbound) |

---

## 3. Architecture & Key Components

### Core Traits & Local Dataflow

```text
[owo print <action> / owo mcp --service print / owo ui print]
   |  (0600 AF_UNIX: owod.sock -> ~/Library/Application Support/owo/print/control.sock, getpeereid + LOCAL_PEERTOKEN)
   v
[libexec/owo-printd (aarch64-apple-darwin, off $PATH)]
   |-- Config: ~/.config/owo/print.toml (non-secret profiles, validated vs schemas/v1/print.schema.json)
   |-- Secrets: macOS Keychain (WhenUnlockedThisDeviceOnly) -> Bambu LAN Access Code
   |-- SlicerBackend trait (local subprocess, explicit argv, shell=false)
   |     ├── OrcaSlicerBackend  (OrcaSlicer CLI headless slice -> .gcode.3mf + metadata)
   |     └── BambuStudioBackend (BambuStudio CLI headless slice -> .gcode.3mf + metadata)
   |-- LanIpValidator (fail-closed IPv4 RFC 1918 / 169.254.0.0/16 gate; rejects public IPs, cloud metadata, loopback, DNS)
   |-- PrinterBackend trait (strictly pinned LAN IP only)
   |     ├── BambuLanBackend    (H2C Vortek multi-hotend + AMS: TLS MQTT :8883, FTPS :990, local camera)
   |     └── KlipperLanBackend  (extensible future adapter for LAN Moonraker printers)
   '-- PolicyGate (mcp-policy.toml, default allow) & Build-Plate Readiness Gate
         ├── Read-only / slice: list_printers, get_status, get_ams_vortek, get_camera_snapshot,
         │     list_files, slice_model, cad_to_plate, inspect_3mf, get_approval, queue_list
         ├── Local queue mutations (queue.json only): queue_add, queue_remove, queue_reorder
         └── Physical & plate-gate actions (risk_tier: physical; opt-in prompt-user via mcp-policy.toml):
               upload_and_start_print, pause_print, resume_print, stop_print, set_temps,
               set_chamber_light, set_speed_profile, send_gcode, queue_start_next,
               queue_confirm_plate_cleared
               -> When prompt-user is configured, stages Micro-Approval Card (live bed frame + temps + Vortek/AMS map) in `owo ui print`
```

Key architectural components:
1. **`LanIpValidator` (Fail-Closed LAN-Only Gate):**
   - Every outbound printer connection (`MQTT :8883`, `FTPS :990`, local camera stream) passes through a single validated `LanPrinterIp` newtype that parses raw IPv4 literals only (never DNS hostnames that could rebind to public IPs) and accepts **only** RFC 1918 private ranges (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) and link-local (`169.254.0.0/16`, excluding cloud metadata endpoints `169.254.169.254` IMDS and `169.254.170.2` AWS ECS task metadata).
   - Public routable IPs, cloud metadata endpoints (`169.254.169.254`, `169.254.170.2`), loopback (`127.0.0.0/8`, `::1`), CGNAT (`100.64.0.0/10`), multicast/broadcast/unspecified (`0.0.0.0`), IPv6 public addresses, and unparsed hostnames fail closed with typed errors before any socket is created.
2. **Bambu Lab H2C LAN Only + Developer Mode Adapter (`BambuLanBackend`):**
   - Communicates exclusively over local TLS (`MQTT :8883` for telemetry and commands, `FTPS :990` for `.gcode.3mf` upload, and local camera stream for bed inspection) authenticated by the printer's Access Code retrieved on demand from macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`) and zeroized in RAM on drop.
   - Models H2C **Vortek multi-hotend** toolhead state (active nozzle diameter/material, per-hotend temps, chamber heater/vent state) alongside AMS tray filament mapping so pre-print verification catches nozzle/material mismatches before printing.
3. **Headless Slicer Wrapper (`SlicerBackend`):**
   - Wraps user-installed `OrcaSlicer` or `BambuStudio` CLI binaries via direct `std::process::Command` argv execution (zero `sh -c`), enforcing bounded timeouts, symlink-free output directories, and strict validation of `.stl` / `.step` / `.3mf` input paths.
   - Parses sliced `.gcode.3mf` metadata (estimated print duration, filament mass per Vortek hotend / AMS tray, bed temperature, nozzle temperature, layer count) for CLI reporting, MCP responses, and Micro-Approval Card display.
4. **Physical Safety Gate, Build-Plate Readiness Gate & Pillar 5 MCP Surface (23 `owo_print_*` tools):**
   - Every user capability routes through the same core command layer and is exposed over `0600` `AF_UNIX` Service RPC v1 (`owo_print_*`, matching `crates/owo-print-cli/src/catalog.rs`):
     - **Direct (`read-only` / non-physical — 10 tools):** `owo_print_list_printers`, `owo_print_get_status`, `owo_print_get_ams_vortek`, `owo_print_get_camera_snapshot`, `owo_print_list_files`, `owo_print_slice_model`, `owo_print_cad_to_plate`, `owo_print_inspect_3mf`, `owo_print_get_approval`, `owo_print_queue_list`.
     - **Local queue mutations (`queue.json` only, never move hardware — 3 tools):** `owo_print_queue_add`, `owo_print_queue_remove`, `owo_print_queue_reorder`.
     - **Physical & plate-gate actions (`risk_tier: physical` — 10 tools; execute directly under default `allow`, or stage Micro-Approval Cards when `prompt-user` is opted into in `mcp-policy.toml`):** `owo_print_upload_and_start_print`, `owo_print_pause_print`, `owo_print_resume_print`, `owo_print_stop_print`, `owo_print_set_temps`, `owo_print_set_chamber_light`, `owo_print_set_speed_profile`, `owo_print_send_gcode`, `owo_print_queue_start_next`, `owo_print_queue_confirm_plate_cleared`.
   - **Build-Plate Readiness Gate (`ready` / `printing` / `awaiting_plate_clear`):**
     - Each printer tracks build-plate readiness in the local queue state, and `owo-printd` watches every `printing` plate (every 5 s) so job completion transitions to `awaiting_plate_clear` even when nobody is polling.
     - Both queued starts (`owo_print_queue_start_next`) and ad-hoc starts (`owo_print_upload_and_start_print`) require a `ready` plate; once approved, starting a print locks the plate until a human approves an `owo_print_queue_confirm_plate_cleared` card showing a live bed camera frame.
     - `owo_print_resume_print` is refused once the job has ended and the plate is awaiting plate-clear.
     - Approve-time re-checks for ad-hoc start and resume run under the `queue.json` lock (acquired before the approval card store lock), leaving a refused card pending rather than executing against a stale plate state.
   - When `prompt-user` is opted into in `mcp-policy.toml`, physical and plate-gate actions stage an immutable, single-use, short-TTL approval payload and open a 1-click **Micro-Approval Card** in `owo ui print` displaying:
     1. Fresh **live bed camera frame** (so the human verifies the build plate is clear);
     2. **Current vs. target temperatures** (nozzle(s), bed, chamber);
     3. **Vortek hotend & AMS filament mapping** plus exact job/G-code summary.
   - Canceling, closing, or timing out the card fails closed with zero printer commands transmitted.

---

## 4. Apple Silicon M-Series Performance Design

Per [`policies/apple-silicon-performance.md`](../policies/apple-silicon-performance.md):

- **Native `aarch64-apple-darwin` Only:** Pure Rust (`edition = "2024"`, `-C target-cpu=apple-m1`, thin LTO, `panic = "abort"`, `--locked`). Zero Intel slices, zero Electron runtime.
- **Event-Driven & Low Idle Footprint:** `owo-printd` uses event-driven I/O on `QOS_CLASS_UTILITY` Efficiency cores and disconnects/sleeps cleanly when no printers are active; `owo ui print` renders on demand inside `OwO Mux` or a browser and exits when closed.
- **Bounded Frame & Upload Buffers:** Camera frames are capped to explicit byte budgets (`camera_frame_max_bytes`, default `2 MiB`) and decoded/forwarded without unbounded heap growth.

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 and [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **LAN-Only Peripheral Boundary** | Cloud phone-home, SSRF to public internet or cloud metadata, DNS rebinding, or loopback service pivot | `LanIpValidator` accepts **only** pinned RFC 1918 (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) and link-local (`169.254.0.0/16`, excluding cloud metadata endpoints `169.254.169.254` IMDS and `169.254.170.2` AWS ECS task metadata) IPv4 literals. Public IPs, CGNAT (`100.64.0.0/10`), cloud metadata endpoints (`169.254.169.254`, `169.254.170.2`), loopback (`127.0.0.0/8`), unspecified (`0.0.0.0`), and DNS hostnames fail closed before socket creation. Zero Bambu Cloud endpoints exist anywhere in the binary. |
| **Physical Printer Safety & Opt-In Approvals (Pillar 5)** | Accidental print onto an occupied bed or unwanted physical actuation | Build-plate readiness (`ready` / `printing` / `awaiting_plate_clear`) is enforced under the `queue.json` lock, and post-end resume is refused. All 10 physical and plate-gate tools obey `~/.config/owo/mcp-policy.toml` (Start-Free Default: `allow`); users who opt into `prompt-user` receive a 1-click human Micro-Approval Card showing the live bed camera frame (`safety.require_live_bed_frame`), temps, and Vortek/AMS mapping before actuation. |
| **Access Code & Secret Hygiene** | Plaintext Bambu Access Codes leaking in `~/.config/owo/print.toml`, git repos, logs, or MCP outputs | `schemas/v1/print.schema.json` enforces `additionalProperties: false` and forbids `access_code` / `password` / `secret` / `token` keys in TOML. Access Codes live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), zeroized on drop, and never logged or emitted over MCP/IPC. |
| **Headless Slicer Subprocess** | Shell injection or path traversal via untrusted mesh filenames or slicer profile args | `SlicerBackend` invokes `OrcaSlicer` / `BambuStudio` CLI directly via `Command` argv arrays (zero `sh -c`), rejects `..` / NUL / symlink escapes on all input/output paths, and enforces bounded execution timeouts. |
| **Local IPC (`control.sock`)** | Unauthorized local process driving the printer daemon | `~/Library/Application Support/owo/print/control.sock` is created `0600` inside a `0700` non-symlink directory and verifies `getpeereid()` UID + `LOCAL_PEERTOKEN` on every connection. |
| **TLS Verification on LAN** | MITM on shared LAN intercepting Access Code or injecting commands | Printer TLS connections pin the printer's certificate SHA-256 fingerprint (stored per printer profile / Keychain) after initial user-confirmed LAN pairing. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 06)

Normative visual design: [Figma Page 06 — OwO Print](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-7) (`4` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 4-Tab Layout (`Live Printer · 3D Plate · Queue · AMS / Vortek`):**
  1. **`Live Printer`** — Info-serving telemetry layout (live bed camera, nozzle/bed/chamber temps, progress) with primary action buttons anchored at the bottom and the **Plate-Cleared** safety gate.
  2. **`3D Plate`** — Build plate preview and slice inspection.
  3. **`Queue`** — Local print queue status and ordering.
  4. **`AMS / Vortek`** — Multi-hotend / filament tray mapping and status.

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` (including `schemas/v1/print.schema.json`, `tokens/`, `themes/`, and `ui-kit/`) via `scripts/sync-spec.sh` with zero-drift CI.
- **With OwO Control (`owo` / `owo ui` / `owo mcp`):**
  - Configuration lives in `~/.config/owo/print.toml` (`0600`, validated against `.owo-spec/schemas/v1/print.schema.json`).
  - `owo ui print` serves the live camera, telemetry, Vortek/AMS map, and Physical Safety Micro-Approval Cards using `.owo-spec/ui-kit/` + `.owo-spec/themes/`.
  - `owo mcp --service print` routes `owo_print_*` calls over `~/Library/Application Support/owo/print/control.sock` governed by `~/.config/owo/mcp-policy.toml` (`services.print`).
- **With OwO Mux (Opt-In `[mux_bridge]` & Webview Session):**
  - Opens `owo ui print` as a [Mux webview session](owo-control.md#mux-webview-sessions) over `owo-ui://` (`0600` `AF_UNIX`, 0 TCP ports) alongside CAD/build agent sessions.
  - Optional `[mux_bridge]` table in `~/.config/owo/print.toml` (`schemas/v1/print.schema.json`; fail-closed default `enabled = false` — zero threads, zero `AF_UNIX` probes, zero idle wakeups when omitted or disabled) registers active printers (`mode = "per_printer"` or `"fleet"`, configurable `folder` default `"3D Print"`) in `OwO Mux`'s Left Sidebar via `owo-ctl/v1` / `mux/control.sock` IPC (`mux.register_external_app_session` with `surface: "print"`, or deep-linked `"print/<printer_id>"`). Clicking a printer session acknowledges `unread_attention` and opens/focuses `owo ui print` as a Mux webview session.
  - Translates printer state into `OwO Mux`'s 4-state attention vocabulary (`error` > `needs_attention` > `running` > `stopped`, highest severity wins; `error` and `needs_attention` bypass `debounce_ms` immediately, steady-state updates coalesce and deduplicate; reconnect uses bounded exponential backoff `reconnect_initial_ms..=reconnect_max_ms` and never blocks or panics printer telemetry). Sidebar titles and subtitles never include LAN IPs, access codes, TLS certs, or filesystem paths.
- **With OwO Maker (`OwO-Workshop/owo-maker`, `build123d` / `ADR-0014`):** Pairs lean standalone `OwO Print` with `OwO Maker` (and official Figma MCP) in the **OwO Maker** persona suite (`owo mcp --profile maker`), bridging local `build123d` `.step` / `.stl` exports straight into headless slicing and human-approved test prints on Bambu Lab H2C without leaving the local FOSS + LAN workflow.

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Writing a 3D slicer, mesh boolean engine, or G-code toolpath generator from scratch.
- Connecting to Bambu Cloud, MakerWorld, OctoEverywhere, or any internet-routed printer relay.
- Bypassing opt-in `prompt-user` Micro-Approval Cards when configured in `mcp-policy.toml`.
- Shipping a separate native macOS GUI `.app` (all visual inspection and approvals run in `owo ui print`).
- Supporting Intel (`x86_64`), Linux, or Windows host builds.

### Open Architecture Decisions
1. **Bambu Lab H2C Camera Transport & VideoToolbox Decode:** Confirm exact H2C LAN-Only + Developer Mode camera framing (RTSPS vs. Bambu chamber TLS JPEG stream) on live hardware and benchmark native Apple Silicon hardware decode vs. single-frame JPEG extraction for Micro-Approval Cards.
2. **Vortek Multi-Hotend MQTT Payload Schema:** Lock the exact H2C Vortek multi-hotend JSON telemetry fields (nozzle rack IDs, active hotend index, per-nozzle offsets/temps) from real LAN MQTT `:8883` captures before tagging `v0.1.0`.
3. **Klipper / Moonraker LAN Adapter Priority:** Keep `PrinterBackend` cleanly decoupled from Bambu-specific MQTT types from day one so adding LAN-only Moonraker HTTP/WebSocket support later requires zero core refactor.
