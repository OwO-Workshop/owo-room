# Product Design Document: OwO Engine

**OwO Engine** (`OwO-Workshop/owo-engine`, retiring the exploratory `owo-gaming` slug per [`TRADEMARK.md`](../TRADEMARK.md)) is a **Layer 2** standalone, local-first, all-Rust low-poly 3D game engine and authoring editor in **The OwO Line**. It pairs a zero-float, zero-`i128` fixed-point simulation core, bake-time enforced PS1/N64 "limit the canvas" budgets, total Rhai (`no_float`) scriptability, Trackmania-model seeded determinism, progressive WebGPU/WASM asset streaming, and OwO's 3-Surface Contract (`owo engine <action>`, `owo mcp --service engine`, `owo ui engine`).

---

## 1. Product Description

### What It Does
- **Deterministic Low-Poly Rust Engine & Editor:** Provides a zero-float, zero-`i128` fixed-point and integer simulation core (`owo-engine-sim`) paired with a live authoring editor (`owo ui engine`) that compiles editable text Scene IR (`.ron`/`.toml`) and scripts into bit-exact native Apple Silicon (`120 Hz` Metal host/CI) and browser (`wasm32-unknown-unknown` WebGPU/WASM) builds.
- **Total Deterministic Scriptability:** Exposes one unified deterministic command and Rhai (`no_float`) scripting seam across gameplay rules, procedural level/mesh/palette generation, editor brushes, camera rigs, HUD bindings, audio patches, and AI test bots.
- **Trackmania-Model Seeded Runs & Replays:** Reduces any run to a tiny `(world_seed, map_hash, input_tape)` triple (`15–50 KB` per 10 minutes), enabling multi-ghost racing, headless `1,000x+` replay verification, instant `< 1 ms` Play-In-Editor (PIE) snapshot/restore, and scrubbable/branchable timelines.
- **Progressive Web Asset Streaming:** Boots shipped WebGPU games to first playable frame in `< 1 s` from a `< 1–2 MB` `core.lpak` (including the complete `SIM` section) while streaming content-addressed `chunk_<blake3>.lpak` `RENDER` and audio packs asynchronously without ever perturbing simulation state.
- **3-Surface Contract & Live Watchable Agent Play (`CHARTER.md` Pillar 5):** Exposes local `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`owo_engine_*` and `owo_engine_play_*`, routed via `owo mcp --service engine` / `owo mcp --profile engine`, with direct `control.sock` fallback when `owod` is absent), unified CLI (`owo engine <action>`), and on-demand local WebView (`owo ui engine`) sharing 1:1 editor and gameplay commands.

### Who It Is For
- Indie game developers, technical artists, and agent-assisted builders on Apple Silicon crafting crisp low-poly 3D games for zero-install browser distribution.
- Teams who want Trackmania-grade deterministic replays, instant time-travel debugging, headless CI playtest verification, and clean git-diffable scenes.
- Creators composing [**OwO Maker**](owo-maker.md) (`Blender 5.2.1 LTS` Metal `.glb` assets) and [**OwO Mux**](owo-mux.md) (parallel coding/QA subagents alongside live playtest viewports).

### What It Is NOT
- **Not a float-based general-purpose engine:** Zero `f32`/`f64` and zero `i128`/`u128` in simulation, physics, or gameplay scripts; photorealistic 4K PBR and raytracing are out of scope.
- **Not a cloud-tethered SaaS editor:** Zero mandatory accounts, remote asset stores, or telemetry servers; 100% local-first Zone B1 host runtime.
- **Not a separate native app window fighting `OwO Mux`:** Zero standalone product menu-bar icons, private HTTP servers, or competing desktop chrome (`owo ui engine` + optional `OwO Mux` Docked Metal Stage only).
- **Not a Lua, LuaJIT, or JavaScript simulation runtime:** JS and Lua are strictly banned from simulation ticks due to `f64` and platform `libm` ULP drift.
- **Not a native desktop/mobile game packager:** Shipped games target the web (`wasm32-unknown-unknown`) exclusively; native Apple Silicon stays strictly for `libexec/owo-engined`, the `.lpak` baker, and headless Metal CI/parity tests.

### 5 Non-Negotiable Core Engine Quirks

| # | Quirk | Binding Architectural Contract |
|---|---|---|
| **1** | **All-Rust, PS1/N64 Low-Poly, Pure Fixed-Point & Ints** | Zero floating-point and zero `i128`/`u128` in simulation/gameplay/physics (`#![deny(clippy::float_arithmetic)]`). Bake-time enforced PS1/N64-era poly and texture ceilings ("limit the canvas"). Compiles to native Apple Silicon Metal (host/editor/CI) and WebGPU/WASM (web game export). |
| **2** | **Everything Is Scriptable** | Gameplay rules, entity behaviors, procedural world/mesh/palette generators, editor tools/brushes, camera rigs, HUD bindings, audio patches, and AI test bots all script through one deterministic command and Rhai (`no_float`) API. |
| **3** | **100% Deterministic with Seeds (Trackmania Model)** | Every run is a pure mathematical function of `(world_seed, map_hash, input_tape)` — bit-identical across `aarch64-macos`, `x86_64-linux`, and shipped `wasm32`. Powers multi-ghost playback, headless `1,000x+` input-only verification, and scrubbable/branchable timelines. |
| **4** | **Progressive Web Asset Streaming** | Web builds boot in `< 1 s` from a `< 1–2 MB` `core.lpak` + `SIM` section while `chunk_<blake3>.lpak` `RENDER` meshes, LODs, palettes, and audio stream on demand. Network timing or chunk failures never perturb sim ticks or `blake3` hashes. |
| **5** | **OwO 4-Tier Testing (`RULE-030`)** | Enforces the full OwO 4-tier pyramid — 1. Unit -> 2. Integration -> 3. Sim -> 4. Agent Fuzzing — across math/physics, Rhai scripts, editor commands, asset streaming, cross-target replay parity, and headless visual regression (`SSIM >= 0.995`). |

---

## 2. Canonical Identity

| Attribute | Value |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-engine` (Layer 2 Game Engine & Authoring Suite; retires placeholder `owo-gaming` per [`TRADEMARK.md`](../TRADEMARK.md)) |
| **Persona Suite** | **OwO Engine** (composes optionally with `OwO Maker` for Blender `.glb` assets and `OwO Mux` for multi-agent + viewport sessions; `owo mcp --profile engine`) |
| **CLI & Daemon** | CLI: `owo engine <action>` (via `bin/owo`; zero standalone product CLI binary) · Daemon (off `$PATH`): `libexec/owo-engined` (`aarch64-apple-darwin`) |
| **WebView Surface** | `owo ui engine` (via `owo-control`, `.owo-spec/ui-kit/` + 9 `.owo-spec/themes/`, inside `OwO Mux` `--surface engine` or ephemeral `127.0.0.1` + `X-OwO-Token` loopback tab; optional `OwO Mux` Docked `120 Hz` Metal Stage) |
| **Drop-In Manifest** | `share/owo/components/engine.json` (self-describing drop-in manifest declaring CLI routing, MCP discovery, UI surface, `csp_opt_in: ["wasm-unsafe-eval"]`, `supports_mux_metal_stage: true`, and purge metadata) |
| **Config (non-secret)** | `~/.config/owo/engine.toml` (`0600`, validated against `schemas/v1/engine.schema.json`) |
| **Control Socket** | `~/Library/Application Support/owo/engine/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN`; standalone fallback when `owod` is absent) |
| **MCP Wire Prefix** | `owo_engine_*` + `owo_engine_play_*` (routed via `owo mcp --service engine` / `owo mcp --profile engine`; `services.engine` in `~/.config/owo/mcp-policy.toml`, Start-Free Default `allow`) |
| **Target Boundary** | Host Toolchain & Daemon: `aarch64-apple-darwin` (Pillar 3, incl. headless Metal CI) · Shipped Game Target: **Web Only** (`wasm32-unknown-unknown` WebGPU/WASM + 10-line dual-WASM WebGL2 fallback) |
| **Homebrew Dependency** | `depends_on "owo"` (Mandatory Shared Runtime Core Rule); zero forced sibling product installs (`owo-maker`, `owo-mux`, etc. remain 100% optional) |
| **License** | Apache-2.0 |

---

## 3. Workspace & 9-Crate Architecture

Determinism is enforced at compile time by isolating pure fixed-point simulation from rendering, audio, and host I/O in separate Cargo workspace crates (`members = ["crates/*"]`, `exclude = ["games/*"]`). Each game under `games/<title>/` is its own isolated Cargo workspace so host daemon features (`std`, file watchers) never leak into `wasm32` / `no_std` builds.

| Crate | Responsibility | Target(s) | Compile-Time Invariants |
|---|---|---|---|
| `owo-engine-math` | `I48F16`, `I16F16`, `I2F30`, `Angle(u32)` BAM, `FxVec3`, `u64::isqrt`, quarter-wave LUT, `cordic` | `no_std` + Native + WASM | `#![deny(clippy::float_arithmetic)]`; bans `f32`/`f64`/`i128`/`u128`; zero `libm` |
| `owo-engine-sim` | Passive-library `#[repr(C)] World`, `Pool<T, N>`, `SimDriver`, KCC, spatial hash, static integer BVH, `blake3`/`chain_hash` | Native + WASM (headless) | `#![deny(clippy::float_arithmetic)]`; `clippy.toml` bans `f32`/`f64`/`i128`/`u128`/`HashMap`/`HashSet`/`SystemTime`/`Instant`/`thread_rng`; zero GPU/OS deps |
| `owo-engine-script` | Sandboxed Rhai (`no_float`) host with registered `Fixed`/`Angle`/`FxVec3`, `BTreeMap` ordered maps, op & memory caps; Phase 3 `wasmi` | Native + WASM | `no_float` mandatory; zero wall-clock or OS RNG bindings; deterministic error codes |
| `owo-engine-asset` | Shared `#[repr(C)]` `.lpak` schema, `SIM`/`RENDER` split, offline baker (`gltf` + `meshopt` + `lz4_flex`), progressive chunk streamer | Native + WASM | Shared types prevent baker/runtime drift; bake-time `|coord| <= 16384` & byte-reproducible output gate |
| `owo-engine-render` | `SIM -> GPU` firewall (`I48F16` camera-relative rebasing), `wgpu` (`v31.x`), 1 Mega-Buffer + 256 Palette LUT, `wesl` shaders, headless capture | Native Metal + Lavapipe + WebGPU | Separate crate (not `#[cfg(wasm32)]`-gated) so native Metal & Linux Lavapipe SSIM tests run directly; read-only view of `World` |
| `owo-engine-audio` | Thin `AudioBackend` trait, `sfxr`/FunDSP procedural patch compiler, `kira` (native) + `web-sys` WebAudio (WASM) + `Null` | Native + WASM | Fire-and-forget event sink from sim; audio decode/latency never feeds back into `World` |
| `owo-engine-editor-ir` | Editable git-friendly Scene/Project IR (`.ron`/`.toml`), `schemars` JSON Schema, `EditorCommand`/`EditorEvent`, undo/redo bus | Native + WASM | Compiles cleanly into immutable runtime `SIM` + `RENDER` bundles; 1:1 parity with `owo_engine_*` MCP |
| `owo-engine-daemon` | `libexec/owo-engined` host daemon: `0600` `AF_UNIX` RPC, `notify` FS watch, Blender 5.2.1 bridge, bounded `job_id` worker pool | `aarch64-apple-darwin` | Zone B1 zero-network; argv-only subprocesses; `256 KiB` RPC / `4 KiB` event caps; `0700` data-plane dirs |
| `owo-engine-web` | `wasm-bindgen` shell, dual-WASM loader, async WebGPU init, `Int32Array` HUD bridge, progressive fetch queue, `#tape=` URL loader | `wasm32-unknown-unknown` | `wgpu` `webgpu`-only default (`200–350 KB` Brotli); single-threaded; pre-allocated arena pools |

---

## 4. Deterministic Simulation, PS1/N64 Budgets & Progressive Streaming

### Zero-Float, Zero-`i128` Fixed-Point Model & Passive-Library Sim
- **Fixed-point types:** `I48F16` (`i64`, add/sub only for large-world positions), `I16F16` (`i32`, widening `i64` intermediate with explicit saturating shifts for local offsets/velocities/narrowphase), `I2F30` (`i32`, unit normals & quaternions), and `Angle(u32)` BAM (wrapping = mod 1 turn; top 3 bits index CORDIC octant directly). `i128` and `u128` are banned engine-wide because `wasm32` lacks native 128-bit integer ops.
- **Static `#[repr(C)] World` & `Pool<T, N>`:** `SimHeader { tick_count, world_seed, map_hash, rng_state }` sits at offset 0 of `#[repr(C)] World` (`Copy + bytemuck::Pod`). Fixed-capacity SoA `Pool<T, N>` uses mark-dead-in-place LIFO free-lists (never swap-remove), so `snapshot = memcpy` (`< 20 us`) captures entity and allocator state atomically and hashes directly with `blake3`.
- **Unified Rust `SimDriver` & Camera Split:** One Rust `SimDriver` (`restore`, `set_input`, `tick`, `state_hash`, `chain_hash`) runs identically on native and WASM with always-on release stamp-asserts. Only mechanical `input_ref_yaw: Angle(u32)` enters `World`; visual follow/orbit/free-fly cameras live strictly outside `World`.
- **Stateless Collision & v1 Physics Scope:** Dual broadphase (power-of-2 bitmask Integer Spatial Hash + baked Static Integer BVH), analytical integer primitives (`AABB`, `Sphere`, `Capsule`, `Triangle`) unified around swept-sphere-vs-triangle, KCC contact-vs-grip split, and single-rigid-body chassis dynamics with 4-wheel swept-sphere spring-damper suspension.

### PS1/N64 "Limit the Canvas" Hardware & Asset Budgets (Bake-Time Gate)
Enforced at bake time by `owo-engine-asset` and `level_validate` (configurable per title in `game.toml`):
- **Hero model (e.g., SxS):** `<= 1,500–3,000` tris (chassis + wheels + suspension).
- **Props / modular kit:** `<= 100–400` tris per mesh (fits cleanly in `u16` submesh indices + 1 Mega-Buffer).
- **On-screen scene budget:** `<= 15,000–30,000` visible tris/frame (`120 Hz` Metal / `60+ Hz` WebGPU).
- **Materials & textures:** Vertex-color + 256-entry 1D Palette LUT first. Optional textures hard-capped at `64x64` or `128x128` px (power-of-two only), indexed 4-bit (16-color) or 8-bit (256-color) CLUT palettes, `Nearest` filtering, **zero 4K PBR maps** (no normal/roughness/AO texture bloat).
- **Per-biome texture VRAM & coordinates:** `<= 2–4 MB` per active streaming chunk; hard local coordinate gate `|coord| <= 16384`.
- **Retro Stylization Suite (render-only):** Toggleable PS1 clip-space vertex snap, flat/Gouraud shading, `4x4` Bayer dither + color quantization, depth/normal outlines, and crisp internal low-res pass (`320x240` / `640x360`) with zero effect on sim hashes.

### `SIM` / `RENDER` `.lpak` Split & Progressive Web Streaming
- **Hard Determinism Invariant:** `owo-engine-sim` reads exclusively from the `SIM` section bundled in `core.lpak`. Visual chunk streaming latency, retries, or network failures **must never** alter simulation ticks or `blake3` hashes (verified by the visual-dressing isolation gate).
- **Two-tier `.lpak` split:**
  - `core.lpak` (`< 1–2 MB`, blocking `< 1 s` boot): engine shell, base 256-entry palette, fallback low-poly primitives, and the complete `SIM` section (colliders, static integer BVH, triggers, scripts, seeds).
  - `chunk_<blake3>.lpak` (on-demand): spatial-zone `RENDER` meshes, LODs, extra palettes, and audio banks baked via `gltf` + `meshopt` + `lz4_flex`.
- **Hitch-free streaming:** Priority fetch queue ranked by camera distance/visibility with `AbortController` cancellation, HTTP Cache + Cache API / IndexedDB persistence, time-sliced `lz4_flex` decode + `queue.write_buffer` capped at `<= 2 ms/frame`, and `64–256 MB` LRU eviction.
- **Web-only shipping target (`wasm32-unknown-unknown`):** Primary `game_webgpu.wasm` (`wgpu` `webgpu`-only, `200–350 KB` Brotli) selected by a 10-line dual-WASM loader on `navigator.gpu`, with automatic fallback to `game_webgl.wasm` on older devices. Shipped `dist/` is 100% static (`index.html`, `.wasm`, `core.lpak`, `chunks/<blake3>.lpak`) with `#tape=` URL deep-link replay sharing.

---

## 5. 3-Layer Cake Rhai Scripting & 3-Surface Parity

### The 3-Layer Cake Scripting Seam

| Layer | Location & Language | Owns | Turnaround |
|---|---|---|---|
| **1. Engine** | `crates/owo-engine-*` (Rust) | Game-agnostic machinery: fixed-point math, `SimDriver`, collision/BVH/spring kernels, `wgpu`, `.lpak` streamer, editor, Rhai host | Engine rebuild |
| **2. Game Core** | `games/<title>/src/` (Rust) | Concrete `#[repr(C)] World` layout + hot per-tick loops (e.g., 4-wheel swept-sphere casts, tire LUT) + registers game Rhai API | Game rebuild |
| **3. Scripts & Data** | `games/<title>/scripts/` (Rhai `no_float`) | Tuning presets, game modes/rules, triggers, biome procgen, camera rigs, HUD, editor brushes, AI bots | `< 5 ms` hot-reload |

Rhai (`no_float`) runs identically on native and `wasm32` with registered `Fixed`/`Angle`/`FxVec3` types, `BTreeMap` ordered maps, and strict per-tick op/depth/allocation caps. Scripts read immutable `ScriptQueryView` queries and emit typed commands applied in canonical order at hook end — zero raw memory, zero floats, zero Lua/JS in sim ticks (Phase 3 adds fuel-metered `wasmi` guest plugins for UGC mods).

### `owo_engine_*` & `owo_engine_play_*` 3-Surface Parity + Live Watchable Agent Play
Every engine mutation and play session routes through the exact same `EditorCommand` / `InputSnapshot` core across **CLI (`owo engine <action>`)**, **MCP (`owo mcp --service engine`)**, and **WebView (`owo ui engine`, Option C Hybrid: `.owo-spec/ui-kit/` chrome + WebGPU `<canvas>` or `OwO Mux` Docked Metal Stage + zero-copy `Int32Array` HUD bridge)**:

| Pillar 5 Tier | MCP Tools (`owo_engine_*` / `owo_engine_play_*`) | CLI Equivalent (`owo engine ...`) | Purpose |
|---|---|---|---|
| **Read-Only** | `owo_engine_scene_query`, `owo_engine_entity_inspect`, `owo_engine_level_validate`, `owo_engine_sim_run`, `owo_engine_replay_verify`, `owo_engine_replay_bisect`, `owo_engine_viewport_capture`, `owo_engine_telemetry_summary` | `scene query`, `entity inspect`, `level validate`, `sim run`, `replay verify`, `replay bisect`, `viewport capture`, `telemetry summary` | Inspect Scene IR, validate budgets/grounding, run `1,000x+` headless sims/bisects, capture offscreen Metal/Lavapipe PNGs |
| **Read-Only / Session (Agent Play)** | `owo_engine_play_session_start`, `owo_engine_play_observe`, `owo_engine_play_act`, `owo_engine_play_rewind` | `play start`, `play observe`, `play act`, `play rewind` | First-class agent gameplay via canonical `InputSnapshot` (zero OS synthetic input): observe state + chase/POV capture, step `N` ticks, rewind/branch via snapshot ring buffer, export ghost `.tape`, live-mirrored in `owo ui engine` for real-time human watching & takeover |
| **Workspace Write** | `owo_engine_scene_mutate`, `owo_engine_palette_generate`, `owo_engine_mesh_generate`, `owo_engine_audio_generate`, `owo_engine_tape_record_bot` | `scene mutate`, `palette generate`, `mesh generate`, `audio generate`, `tape record-bot` | Apply undoable `EditorCommand` batches, generate 256-entry palette LUTs / procedural meshes / `sfxr` audio, record bot `.tape`s |
| **Privileged / Opt-In `prompt-user`** | `owo_engine_baseline_update`, `owo_engine_build_publish_wasm`, `owo_engine_config_write` | `baseline update`, `build publish-wasm`, `config write` | Executes directly under default `allow`, or stages a 3-up visual/build/config diff in a 1-click human Micro-Approval Card when `prompt-user` is opted into in `mcp-policy.toml` |

---

## 6. 4-Tier Testing Contract (RULE-030) & SxS 4-Biome Dogfood Title

### 4-Tier Verification Pyramid

| Tier (`RULE-030`) | Budget | Scope & Required Assertions | Enforcement |
|---|---|---|---|
| **1. Unit** | `< 1 s` | `I48F16`/`I16F16`/`I2F30` saturating overflow guards, `Angle(u32)` BAM & LUT error bounds, analytical collision primitives, Rhai `no_float` bindings & op/memory caps, `.lpak` decoders | `cargo test` + `#![deny(clippy::float_arithmetic)]` + `clippy.toml` |
| **2. Integration** | `1–5 s` | Level grounding, zero overlapping static colliders, `|coord| <= 16384`, `EditorCommand <-> MCP` round-trips, byte-reproducible `.lpak` re-bake, visual-dressing isolation, chunk-fault resilience | Headless `level_validate` + deterministic mock chunk loader |
| **3. Sim (Replay & Visual)** | `2–10 s` | Cross-target parity: bit-exact `state_hash` & `chain_hash` across `aarch64-macos`, `x86_64-linux`, and shipped `wasm32` (`wasmtime`); additive-only golden `.tape` guard; headless Metal & Linux Lavapipe `SSIM >= 0.995` | `replay_verify` + `O(log N)` `replay_bisect` + offscreen `wgpu` |
| **4. Agent Fuzzing** | `100k–1M+` ticks | Zero panics, overflows, OOB pool access, Rhai budget escapes, or level soft-locks across randomized seeds, adversarial tapes, and injected chunk faults | `OwO Harness` `agent-fuzzing` + deterministic Rhai bot drivers + soak runner |

### First Dogfood Title: SxS / UTV 4-Biome Driving Sandbox (`games/sxs-sandbox/`)
Following `CHARTER.md` Pillar 4 (Dogfooding), the vertical slice is an isolated consumer workspace (`games/sxs-sandbox/`) implementing a scriptable Side-by-Side (SxS / UTV) physics driving sandbox (single-rigid-body chassis + 4-wheel swept-sphere spring-damper suspension + Pacejka-lite fixed-point tire LUT + derived visual articulation) across 4 streaming `chunk_<blake3>.lpak` biomes:
1. **Red-Rock Canyon** (`.rock`, `.gravel`) — high-grip slickrock crawls, steep ledges, articulated boulder gardens.
2. **Desert Dunes** (`.sand`, `.salt`) — soft-sand drift bowls, tabletop jumps, flat-out speed runs.
3. **Alpine Mud & Forest** (`.mud`, `.dirt`, `.wood`) — deep rut climbs, log bridges, technical hill-climb switchbacks.
4. **Glacier Ridge** (`.snow`, `.ice`) — low-grip drift hairpins, icy ramp gaps, high-elevation jump chains.

---

## 7. Security-to-a-Fault Threat Model & Invariants

Per [`policies/security.md`](../policies/security.md) and `schemas/v1/engine.schema.json`:

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Zone B1 Zero-Network** | Silent asset exfiltration, telemetry phone-home, or unauthorized remote fetches from host daemon | `local_only = true` is a hard `const` in `engine.schema.json`. `libexec/owo-engined` carries zero outbound network entitlements; telemetry is local opt-in JSONL only. |
| **Subprocess Execution** | Shell injection or path traversal when invoking `blender`, `cargo`, or `wasm-opt` | Direct argv arrays only (zero `sh -c` / `eval`), bounded execution timeouts, and strict rejection of `..`, NUL bytes, and symlink escapes on all workspace/export paths. |
| **Control vs. Data Plane** | Memory exhaustion or socket DoS from large meshes, textures, or runaway build jobs | `owod.sock` / `control.sock` enforce `256 KiB` RPC frame cap, `4 KiB` event cap, and `30 s` `command.invoke` timeout; long jobs return `job_id` immediately and write heavy artifacts to `0700` dirs passed by ID/path only. |
| **Script Sandbox** | Infinite loops, OOM bombs, or host-state leaks inside user/agent Rhai or WASM scripts | Rhai enforces hard per-tick `max_operations`, `max_call_depth`, and string/array allocation caps with zero FS/network/clock bindings; Phase 3 `wasmi` enforces fuel metering. |
| **WebView CSP Boundary** | XSS or arbitrary JS evaluation inside `owo ui engine` | Zero external CDNs/URLs; JS `'unsafe-eval'` strictly banned. Component-scoped `'wasm-unsafe-eval'` opt-in only when WebView WASM path is active (zero opt-in under `OwO Mux` Docked Metal Stage). |
| **Pillar 5 MCP Governance** | Unwanted baseline overwrites, WASM publish, or config edits when guardrails are enabled | `services.engine` follows the Start-Free Default (`allow`); users can opt into `read-only`, `prompt-user` (1-click Micro-Approval Card), or `deny` per-service or per-action (`baseline_update`, `build_publish_wasm`, `config_write`) in `mcp-policy.toml`. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 11)

Normative visual design: [Figma Page 11 — OwO Engine](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-12) (`3` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses navigation into a single `32px` inline tab bar (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked Single Clean Tab Bar (`3D Viewport · Scripts · Shaders · WASM`):**
  1. **`3D Viewport`** — Clean visual PS1/N64 viewport + quiet deterministic replay scrubber (**NO Hierarchy panel, NO Inspector panel, NO double tab bar**).
  2. **`Scripts`** — Rhai (`no_float`) 3-layer cake scripts and live hot-reload diagnostics.
  3. **`Shaders`** — Retro shader/dither/vertex-snap inspection.
  4. **`WASM`** — `wasm32-unknown-unknown` web export & `.lpak` streaming bundle status.

---

## 8. Interfaces & Integration Points

- **With OwO Spec:** Syncs `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/engine.toml` against `schemas/v1/engine.schema.json`, and complies with `TRADEMARK.md` (retiring `owo-gaming`).
- **With OwO Control (`depends_on "owo"`):** Uses `owo-control` as the shared runtime core for `owo engine <action>`, `owo ui engine`, `owo config`, `owo mcp --service engine` / `owo mcp --profile engine`, and Pillar 5 Micro-Approval Cards; `libexec/owo-engined` still runs standalone over its direct `control.sock` if `owod` is absent.
- **With OwO Maker (`OwO-Workshop/owo-maker`):** Consumes headless `Blender 5.2.1 LTS` Metal `.glb` exports directly into `owo-engine-asset` for PS1/N64 low-poly kits, LODs, and procedural geometry.
- **With OwO Mux (`OwO-Workshop/owo-mux`):** Hosts `owo ui engine` (or the optional `120 Hz` Docked Metal Stage) side-by-side with parallel coding/QA subagent terminals, replay scrubbers, and live watchable agent play sessions in one window.
- **With Official Figma MCP:** Composes directly with Figma's official MCP (zero OwO wrapper, same pattern as `OwO Maker`) for UI/HUD layout and source palette artwork baked into indexed 4-bit/8-bit CLUTs.
