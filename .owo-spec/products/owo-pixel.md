# Product Design Document: OwO Pixel

**OwO Pixel** (`OwO-Workshop/owo-pixel`) is a **Layer 2** standalone, local-first Aseprite-style pixel art, animation, and deterministic PS1/N64 retro texture editor in **The OwO Line**. It pairs a **Zero-WASM Canvas2D** `owo ui pixel` surface preserving strict CSP (zero `'wasm-unsafe-eval'` required), a pure-integer seeded toroidal noise generator with 8 biome presets, `OwO Engine` `64x64` / `128x128` 4-bit & 8-bit CLUT presets, `OwO Spec` `16x16` OwO Buddy presets, full `.opix` / PNG / GIF / JSON / `.aseprite` interoperability, and OwO's 3-Surface Contract (`owo pixel <action>`, `owo mcp --service pixel`, `owo ui pixel`) with live watchable agent painting, `Cmd+Z` batch undo, and Instant Human Takeover Lock.

---

## 1. Product Description

### What It Does
- **Local-First Aseprite-Style Pixel Art & Animation Editor:** Provides layers, cels, frame timelines, animation tags, onion-skinning, indexed CLUT & RGBA palettes, tile-wrap preview, pixel-perfect brush/fill/dither tools, and deterministic `.opix` project files backed by a local Apple Silicon host daemon (`libexec/owo-pixeld`).
- **Zero-WASM Canvas2D `owo ui pixel` Surface (Strict CSP):** Renders the interactive pixel viewport directly on HTML5 Canvas2D inside `owo ui pixel` (hosted in `OwO Mux` `WKWebView` over `owo-ui://` `0600` `AF_UNIX` or a hardened `127.0.0.1` loopback tab) with **zero WebAssembly** and **zero `'wasm-unsafe-eval'` CSP opt-in** (`csp_opt_in: []`).
- **Pure-Integer Seeded Toroidal Noise Generator & 8 Biome Presets:** Generates seamless tileable retro textures using pure-integer deterministic math (zero floating-point drift) across 8 built-in biome/material presets, producing bit-identical pixel buffers for any `(seed, preset, width, height, palette)` tuple.
- **OwO Engine CLUT & OwO Spec Buddy Presets:** Ships first-class presets for [**OwO Engine**](owo-engine.md) PS1/N64 `64x64` and `128x128` 4-bit (16-color) and 8-bit (256-color) CLUT textures alongside [**OwO Spec**](../CHARTER.md) `16x16` 2-color OwO Buddy sprite sheets (4 poses x 8 frames).
- **3-Surface Parity & Live Watchable Agent Painting (`CHARTER.md` Pillar 5):** Exposes local `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`owo_pixel_*`, routed via `owo mcp --service pixel`, with direct `control.sock` fallback when `owod` is absent), unified CLI (`owo pixel <action>`), and live-mirrored `owo ui pixel` where every agent paint batch streams in real time, collapses to one `Cmd+Z` undo step, and yields immediately to **Instant Human Takeover Lock**.

### Who It Is For
- Game developers, pixel artists, and agent-assisted builders crafting PS1/N64 retro textures for [**OwO Engine**](owo-engine.md), `16x16` **OwO Buddy** sprites for [**OwO Mux**](owo-mux.md) / `OwO Spec`, or animated sprite sheets without cloud accounts or proprietary SaaS.
- Teams who want deterministic, git-diffable pixel assets, Aseprite `.aseprite` interoperability, and safe real-time collaboration with coding/art agents.

### What It Is NOT
- **Not a WASM-dependent web editor:** `owo ui pixel` uses pure Canvas2D and host-daemon compute — it never requests `'wasm-unsafe-eval'` or `'unsafe-eval'`.
- **Not a cloud SaaS or account-walled art tool:** Zero accounts, zero remote asset libraries, zero telemetry; 100% local-first Zone B1 host runtime (`local_only = true`).
- **Not a separate native app window fighting `OwO Mux`:** Zero standalone `.app` bundle, zero menu-bar status item, zero private web server (`owo ui pixel` via `owo-control` / `OwO Mux` only).
- **Not a 4K PBR or photorealistic texture suite:** Intentionally bounded for pixel art, animated sprites, and PS1/N64 indexed CLUT textures.
- **Not an unconstrained agent canvas writer:** Prompt-injected agents cannot silently overwrite golden baselines, export outside the workspace root, or fight the human cursor while Instant Human Takeover Lock is active.

### 5 Non-Negotiable Core Quirks

| # | Quirk | Binding Architectural Contract |
|---|---|---|
| **1** | **Zero-WASM Canvas2D Strict CSP** | `owo ui pixel` renders via native HTML5 Canvas2D (`imageSmoothingEnabled = false`) with zero WASM modules, zero `'wasm-unsafe-eval'` (`csp_opt_in: []`), zero `'unsafe-eval'`, and zero external URLs. |
| **2** | **Pure-Integer Seeded Toroidal Noise** | Procedural texture generation uses pure integer arithmetic (zero `f32`/`f64` drift) with exact toroidal `X`/`Y` wrapping so identical `(seed, preset, dimensions, palette)` inputs produce bit-identical textures on every run. |
| **3** | **OwO Engine CLUT & OwO Buddy Presets** | Built-in project templates enforce `OwO Engine` `64x64` / `128x128` 4-bit (16-color) & 8-bit (256-color) CLUT budgets and `OwO Spec` `16x16` 2-color OwO Buddy invariants (4 poses x 8 frames). |
| **4** | **Live Watchable Agent Painting, `Cmd+Z` Batch Undo & Instant Human Takeover Lock** | Agent mutations stream live into `owo ui pixel` as atomic labeled batches (one `Cmd+Z` reverts the entire batch); any human canvas interaction immediately engages the Instant Human Takeover Lock, blocking agent writes until released. |
| **5** | **OwO 4-Tier Testing (`RULE-030`)** | Enforces Unit -> Integration -> Sim -> Agent Fuzzing across integer noise determinism, CLUT quantization, `.opix`/PNG/GIF/JSON/`.aseprite` codecs, takeover-lock races, and strict CSP/path-confinement gates. |

---

## 2. Canonical Identity

| Attribute | Value |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-pixel` (Layer 2 Pixel Art, Animation & Retro Texture Editor) |
| **Persona Suite** | **OwO Engine** / à-la-carte (composes optionally with `OwO Engine` for PS1/N64 CLUT textures, `OwO Spec` for `16x16` OwO Buddy kits, and `OwO Mux` for multi-agent + live canvas sessions) |
| **CLI & Daemon** | CLI: `owo pixel <action>` (via `bin/owo`; zero standalone `$PATH` binary) · Daemon (off `$PATH`): `libexec/owo-pixeld` (`aarch64-apple-darwin`) |
| **WebView Surface** | `owo ui pixel` (via `owo-control`, `.owo-spec/ui-kit/` + 9 `.owo-spec/themes/`, pure Zero-WASM Canvas2D inside `OwO Mux` `--surface pixel` or ephemeral `127.0.0.1` + `X-OwO-Token` loopback tab) |
| **Drop-In Manifest** | `share/owo/components/pixel.json` (self-describing drop-in manifest declaring CLI routing, MCP discovery, UI surface, `csp_opt_in: []`, `supports_mux_metal_stage: false`, and purge metadata) |
| **Config (non-secret)** | `~/.config/owo/pixel.toml` (`0600`, validated against `schemas/v1/pixel.schema.json`) |
| **Control Socket** | `~/Library/Application Support/owo/pixel/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`; standalone fallback when `owod` is absent) |
| **MCP Wire Prefix** | `owo_pixel_*` (routed via `owo mcp --service pixel`; `services.pixel` in `~/.config/owo/mcp-policy.toml`, Start-Free Default `allow`) |
| **Target Boundary** | Host Daemon & CLI: `aarch64-apple-darwin` (`libexec/owo-pixeld` off `$PATH`) · UI Surface: Zero-WASM Canvas2D (`owo ui pixel`, strict CSP) |
| **Env Vars** | `OWO_PIXEL_*` |
| **Homebrew Dependency** | `depends_on "owo"` (Mandatory Shared Runtime Core Rule); zero forced sibling product installs |
| **License** | Apache-2.0 |

---

## 3. Canvas2D Zero-WASM Surface & Deterministic Core

### Zero-WASM Canvas2D `owo ui pixel` Architecture
- **Authoritative Host Core (`libexec/owo-pixeld`):** All pixel buffers, indexed CLUT palettes, layer/cel stacks, frame timelines, undo/redo ring buffers, codecs, and procedural generators live in native Apple Silicon Rust inside `libexec/owo-pixeld`.
- **Thin Zero-WASM Viewport (`owo ui pixel`):** The browser/WebView bundle uses vanilla ES modules + `.owo-spec/ui-kit/` + `.owo-spec/themes/` + HTML5 Canvas2D (`putImageData` / integer nearest-neighbor scaling) with **zero WebAssembly**. Its component manifest sets `csp_opt_in: []`, preserving strict Content-Security-Policy (`script-src 'self'`, zero `'wasm-unsafe-eval'`, zero `'unsafe-eval'`, zero external URLs).
- **Live Mirroring:** Mutations from `owo pixel <action>`, `owo mcp --service pixel`, or human pointer events all commit to `libexec/owo-pixeld` and broadcast compact dirty-rect / frame-revision events over `0600` `AF_UNIX` so `owo ui pixel` stays frame-accurate without polling.

### Pure-Integer Seeded Toroidal Noise Generator & 8 Biome Presets
Every procedural texture runs through a pure-integer deterministic value/Worley/Bayer-dither pipeline on a modular toroidal lattice (`(x mod W, y mod H)`), guaranteeing seamless tiling with zero edge seams and bit-exact reproducibility:

| # | Preset ID | Surface / Biome | Primary Consumer |
|---|---|---|---|
| **1** | `red_rock_canyon` | Stratified sandstone, slickrock ledges & dry gravel | `OwO Engine` SxS Biome 1 (Red-Rock Canyon) |
| **2** | `desert_dunes` | Wind-rippled sand ridges & cracked alkali salt flats | `OwO Engine` SxS Biome 2 (Desert Dunes) |
| **3** | `alpine_mud_forest` | Wet loam, moss patches, pine needles & bark grain | `OwO Engine` SxS Biome 3 (Alpine Mud & Forest) |
| **4** | `glacier_ridge` | Packed snowdrifts, glacial blue ice & frost fissures | `OwO Engine` SxS Biome 4 (Glacier Ridge) |
| **5** | `cobblestone_masonry` | Interlocking retro stone blocks & recessed mortar | Modular ruins, ramps & props |
| **6** | `weathered_wood` | Grain-aligned planks, knots & bridge decking | Log bridges, crates & structures |
| **7** | `brushed_metal` | Riveted steel plates, diamond tread & industrial grates | Vehicle chassis, signage & sci-fi trim |
| **8** | `retro_foliage` | Dithered leaf canopies, turf tufts & ground cover | Low-poly trees, bushes & terrain decals |

---

## 4. Presets, Formats & Asset Interoperability

### Canonical Presets
- **`OwO Engine` PS1/N64 CLUT Presets:**
  - Dimensions: `64x64` and `128x128` (power-of-two only, matching [`products/owo-engine.md`](owo-engine.md) §4 bake-time texture ceilings).
  - Palettes: Indexed **4-bit (16-color)** and **8-bit (256-color)** CLUTs with `Nearest` filtering and optional `4x4` Bayer ordered dithering.
  - Export emits palette-indexed PNG + CLUT JSON metadata directly consumable by `owo-engine-asset`.
- **`OwO Spec` `16x16` OwO Buddy Presets:**
  - Dimensions: `16x16` logical pixel grid (`@4x` `64x64` Retina preview), 4 animation poses x 8 frames (`32` frames per character).
  - Invariant: Strict **2-color** opaque palette (up to 2 opaque colors per frame — 1 flat signature color from `tokens/tokens.json` + Pure White `#FFFFFF` — on a transparent RGBA background) validated before export, matching `assets/owo-buddies/` in `OwO-Workshop/owo-spec`.

### Supported Formats

| Format | Direction | Purpose & Invariants |
|---|---|---|
| **`.opix`** | Read / Write (Canonical) | Native local-first project format storing versioned header, canvas dimensions, indexed/RGBA layers, cels, frame durations, animation tags, CLUT palettes, and toroidal generator seed metadata; deterministic canonical serialization for clean diffs. |
| **`PNG`** | Import / Export | Lossless single-frame or packed sprite-sheet PNG supporting 4-bit / 8-bit indexed PLTE chunks and 32-bit RGBA. |
| **`GIF`** | Import / Export | Animated sprite-sheet GIF preserving per-frame delay timings, loop count, and indexed color table. |
| **`JSON`** | Import / Export | Machine-readable sprite-sheet atlas frames, animation tag ranges, pivot points, and CLUT palette hex/RGB tables (compatible with `OwO Engine` and `OwO Spec` manifests). |
| **`.aseprite`** | Import / Export | Clean-room binary parser/writer for Aseprite layers, cels, palettes, frame durations, and tags with bounded decompression and strict integer-overflow checks. |

---

## 5. `owo_pixel_*` 3-Surface Parity & Live Watchable Agent Painting

Every document, layer, palette, noise, undo, and export action routes through the exact same core command bus across **CLI (`owo pixel <action>`)**, **MCP (`owo mcp --service pixel`)**, and **WebView (`owo ui pixel`)**:

| Pillar 5 Tier | MCP Tools (`owo_pixel_*`) | CLI Equivalent (`owo pixel ...`) | Purpose |
|---|---|---|---|
| **Read-Only** | `owo_pixel_doc_inspect`, `owo_pixel_layer_list`, `owo_pixel_palette_get`, `owo_pixel_frame_render`, `owo_pixel_preset_list`, `owo_pixel_history_list`, `owo_pixel_lock_status` | `doc inspect`, `layer list`, `palette get`, `frame render`, `preset list`, `history list`, `lock status` | Inspect document metadata, layers/cels, CLUT palettes, presets, undo stack, human takeover lock state, and render PNG previews |
| **Workspace Write** | `owo_pixel_doc_create`, `owo_pixel_paint_batch`, `owo_pixel_layer_mutate`, `owo_pixel_frame_mutate`, `owo_pixel_palette_set`, `owo_pixel_noise_generate`, `owo_pixel_undo`, `owo_pixel_redo`, `owo_pixel_export_workspace` | `doc create`, `paint batch`, `layer mutate`, `frame mutate`, `palette set`, `noise generate`, `undo`, `redo`, `export workspace` | Create documents from presets, apply atomic paint batches, mutate layers/frames/palettes, run toroidal noise presets, undo/redo, and export inside the allowed workspace root |
| **Privileged / Opt-In `prompt-user`** | `owo_pixel_baseline_overwrite`, `owo_pixel_export_outside_workspace`, `owo_pixel_config_write` | `baseline overwrite`, `export outside-workspace`, `config write` | Executes directly under default `allow`, or stages visual before/after or path/config diff in a 1-click human Micro-Approval Card when `prompt-user` is opted into in `mcp-policy.toml` |

### Live Watchable Agent Painting, `Cmd+Z` Batch Undo & Instant Human Takeover Lock
- **Atomic Watchable Batches:** Agents issue grouped operations via `owo_pixel_paint_batch` (strokes, fills, dither patterns, noise fills) with a human-readable batch label. `owo ui pixel` animates/streams the batch live onto Canvas2D so the human can observe every change as it lands.
- **Single-Step `Cmd+Z` Batch Undo:** Each completed agent batch pushes exactly **one** reversible snapshot delta onto the bounded undo stack. Pressing `Cmd+Z` (or invoking `owo_pixel_undo`) reverts the entire agent batch cleanly in one keystroke.
- **Instant Human Takeover Lock:** The instant the human presses a mouse/stylus button on the Canvas2D viewport or toggles the Takeover Lock control, `libexec/owo-pixeld` atomically transitions the session into `human_takeover_active`. Any concurrent or subsequent agent write RPC (`owo_pixel_paint_batch`, `owo_pixel_layer_mutate`, etc.) is rejected fail-closed with a structured `human_takeover_active` error — agents can never override or release the human lock; only explicit human release or the configured idle timeout in `~/.config/owo/pixel.toml` restores agent write eligibility.

---

## 6. 4-Tier Testing Contract (RULE-030)

| Tier (`RULE-030`) | Budget | Scope & Required Assertions | Enforcement |
|---|---|---|---|
| **1. Unit** | `< 1 s` | Pure-integer toroidal noise bit-exact determinism across all 8 biome presets, 4-bit/8-bit CLUT quantization & `4x4` Bayer dithering, `16x16` 2-color OwO Buddy invariant validator, `.opix`/PNG/GIF/JSON/`.aseprite` parsers, `Cmd+Z` batch undo/redo stack bounds | `cargo test` (`#![deny(warnings)]`, zero `.unwrap()` on untrusted input) |
| **2. Integration** | `1–5 s` | `owo_pixel_*` 3-surface parity (`CLI <-> MCP <-> UI` command round-trips), `OwO Engine` `64x64`/`128x128` CLUT export loadable by `owo-engine-asset`, `OwO Buddy` `16x16` strip export parity, workspace export root confinement & atomic `mktemp` + `rename(2)` writes | Headless daemon + `0600` `AF_UNIX` integration suite |
| **3. Sim** | `2–10 s` | Simulated multi-step live agent painting sessions interleaved with human pointer takeover events, verifying zero torn frames, deterministic `Cmd+Z` batch rollback, and zero-WASM strict CSP headers on `owo ui pixel` responses | Deterministic session simulator (`--features sim`, zero sim symbols in release) |
| **4. Agent Fuzzing** | `100k+` ops | Fuzz malformed `.aseprite`/`.opix`/PNG/GIF/JSON files, oversized dimension/frame/undo bombs, path traversal (`../../etc`) & symlink export escapes, conflicting namespace probes, and concurrent takeover-lock race attempts | `OwO Harness` `agent-fuzzing` + corpus fuzzer |

---

## 7. Security-to-a-Fault Threat Model & Invariants

Per [`policies/security.md`](../policies/security.md) and `schemas/v1/pixel.schema.json`:

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Zone B1 Zero-Network** | Silent artwork exfiltration, telemetry phone-home, or unauthorized remote asset fetches | `local_only = true` is a hard `const` in `schemas/v1/pixel.schema.json`. `libexec/owo-pixeld` carries zero outbound network entitlements (`app-sandbox = true`, zero HTTP client deps). |
| **Zero-WASM Strict CSP** | Arbitrary script/WASM evaluation or remote asset loads inside `owo ui pixel` | Pure Canvas2D surface sets `csp_opt_in: []` — zero `'wasm-unsafe-eval'`, zero `'unsafe-eval'`, zero external CDNs/URLs. |
| **Bounded Canvas, Frames & Undo** | Memory exhaustion / OOM DoS from untrusted `.aseprite`/`.opix` files or runaway agent loops | `~/.config/owo/pixel.toml` enforces hard upper bounds on canvas width/height, frame count, layer count, and undo history depth; decoders validate bounds before allocation. |
| **Export Path Confinement** | Path traversal (`..`), NUL-byte injection, or symlink escapes overwriting arbitrary host files | Workspace exports resolve canonically under configured allowed export roots; `..`, NUL bytes, and symlink escapes are rejected fail-closed (`reject_symlinks: true`, `atomic_writes: true`). Outside-workspace exports can be gated with opt-in `prompt-user` or `deny` in `mcp-policy.toml`. |
| **Control vs. Data Plane** | Socket DoS or oversized RPC payloads | `owod.sock` / `control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`) enforce `256 KiB` RPC frame cap and `4 KiB` event cap; binary exports write atomically via `mktemp` (`0600`) + `rename(2)` inside `0700` dirs. |
| **Pillar 5 MCP Governance & Takeover Lock** | Unwanted baseline overwrites, config edits, or fighting the human cursor | `services.pixel` follows the Start-Free Default (`allow`), with opt-in `read-only`, `prompt-user`, or `deny` per-service or per-action in `mcp-policy.toml`. Instant Human Takeover Lock (`takeover_lock.allow_agent_release: false` in `pixel.schema.json`) and `local_only: true` remain daemon-enforced Pillar 2 invariants non-bypassable by MCP callers. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 10)

Normative visual design: [Figma Page 10 — OwO Pixel](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-11) (`1` unified frame), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses chrome into a single `32px` compact tool strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked Single Unified Studio View (No Multi-Tab Split):**
  - **Top (`32px`):** Compact tool strip + **`🔒 Human Takeover Lock`** status/toggle.
  - **Center:** Zero-WASM HTML5 Canvas2D pixel viewport.
  - **Bottom:** **Animation Timeline** (`idle` / `walk` / `blink` tags + frame strip).
  - **Right Rail:** **Layers + Palette + Color Picker**.

---

## 8. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/pixel.toml` against `schemas/v1/pixel.schema.json`, and ships canonical `16x16` 2-color **OwO Buddy** presets matching `assets/owo-buddies/`.
- **With OwO Control (`depends_on "owo"`):** Uses `owo-control` as the shared runtime core for `owo pixel <action>`, `owo ui pixel`, `owo config`, `owo mcp --service pixel`, and Pillar 5 Micro-Approval Cards; `libexec/owo-pixeld` still runs standalone over its direct `control.sock` if `owod` is absent.
- **With OwO Engine ([`products/owo-engine.md`](owo-engine.md)):** Exports `64x64` / `128x128` 4-bit & 8-bit CLUT PNG textures and palette JSON directly into `owo-engine-asset` for PS1/N64 low-poly biomes and props.
- **With OwO Mux ([`products/owo-mux.md`](owo-mux.md)):** Hosts `owo ui pixel` (`--surface pixel`) over `owo-ui://` `0600` `AF_UNIX` side-by-side with coding/art agent terminals for live watchable painting and instant human takeover.
- **With OwO Maker ([`products/owo-maker.md`](owo-maker.md)):** Supplies pixel textures, decal sheets, and `OwO Terminal` `600x450` AMOLED bitmap graphics alongside `Blender 5.2.1 LTS` / CAD workflows.
