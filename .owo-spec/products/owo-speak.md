# Product Design Document: OwO Speak

**OwO Speak** is a **Layer 1** sibling to **OwO Mux** in **The OwO Line** (`OwO-Workshop/owo-speak`). It delivers 100% local, zero-network Wispr-style dictation and dual-stream raw meeting transcription built exclusively for Apple Silicon M-series Macs (`aarch64-apple-darwin`, macOS 15/26+).

---

## 1. Product Description

### OwO Speak
A **headless daemon** in **The OwO Line** (zero native settings window, zero menu-bar status item; its dictation pill is the line's one runtime overlay): a native Apple Silicon macOS voice-to-text and raw meeting transcription runtime engineered around a **3-fabric concurrent Apple Silicon pipeline** (CPU real-time audio -> Apple Neural Engine ASR -> Metal GPU local cleanup). Hold or double-tap `Fn` (or **OwO Pad**'s Talk key) to summon a floating `#101113` `NSPanel` pill with a 120 Hz Metal `o w o` waveform styled by `.owo-spec/themes/themes.json` and insert cleaned dictation directly at the cursor; toggle meeting mode to capture dual-stream raw transcripts separating **`Me`** (local microphone) and **`Others`** (Core Audio Process Taps - zero Screen Recording permission, zero virtual audio drivers, zero AI summaries). Configuration, `public_glossary`, vault management, and MCP policy open on demand via **`owo ui speak`** per the [`owo ui` launcher contract](owo-control.md#3a-owo-ui-launcher-contract-normative) (first run and relaunch open it with `--detach`; see [headless daemon lifecycle](owo-control.md#headless-daemon-lifecycle)).

### Who It Is For
- Apple Silicon Mac developers and engineers who want instant, Wispr-class dictation for prompting coding agents and crisp raw meeting transcripts (`Me` / `Others`) without sending a single audio frame or word to a cloud API, without installing virtual audio kernel/HAL drivers, and without granting Screen Recording access.

### What It Is NOT
- **Not a cloud dictation or SaaS meeting bot:** Zero network access in the core app and XPC engine, zero accounts, zero telemetry, zero remote ASR or LLM endpoints.
- **Not an AI meeting summarizer or chatbot:** Meeting mode outputs clean, timestamped raw `Me` / `Others` transcripts only - no hallucinated summaries, action-item bloat, or conversational replies (dictation cleanup runs behind a strict 7-layer anti-chatbot guard).
- **Not an Electron/WebView app or cross-platform binary:** Pure native Apple Silicon (`aarch64-apple-darwin`, macOS 15/26+) built directly on Core Audio, CoreML/ANE, and Metal.

---

## 2. Canonical Identity

| Surface | OwO Speak |
|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-speak` (Layer 1 sibling to `OwO-Workshop/owo-mux`) |
| **macOS App & Bundle ID** | `OwO Speak.app/Contents/MacOS/` (off `$PATH`) · `dev.constdecimalserrno.owo-speak` |
| **Sandboxed Zero-Network Core XPC** | `owo-core.xpc` (embedded off `$PATH`) · `dev.constdecimalserrno.owo-speak.core` (`app-sandbox = true`, zero network entitlements, full CoreML ANE + Metal GPU) |
| **Isolated Model Fetcher** | `libexec/owo-fetch` (off `$PATH`; ephemeral, explicitly user-invoked one-shot downloader; zero TCC permissions; pinned SHA-256 verification; full air-gap local import supported) |
| **CLI, MCP & WebView Surface** | CLI: `owo speak <action>` · MCP: `owo mcp --service speak` (wire prefix `owo_speak_*`, 100% Agent-User Action Parity) · WebView: `owo ui speak` |
| **User Config (`0700` dir / `0600` file, non-secret)** | `~/.config/owo/speak.toml` (`schemas/v1/speak.schema.json`: audio/ASR/cleanup/pill/meetings + optional non-secret `public_glossary` only; zero personal dictionary or snippets) |
| **Encrypted `.owoe` Vault (`0700` dir / `0600` files)** | `~/Library/Application Support/owo/speak/vault/{dictionary.owoe,snippets.owoe,transcripts/}` (versioned `.owoe` `AES-256-GCM` ARMv8 Crypto envelope + Keychain `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`) |
| **Control Socket** | `~/Library/Application Support/owo/speak/control.sock` (`0600`, `getpeereid()` + `LOCAL_PEERTOKEN` auth, enabled by default; MCP defaults `allow` with opt-in `prompt-user` / `require_touch_id`) |
| **Environment Variables** | `OWO_SPEAK_*` |
| **Platform Target** | `aarch64-apple-darwin` (Apple Silicon M1-M4+, macOS 15/26+) exclusively |
| **License** | Apache-2.0 (verbatim 201-line `templates/LICENSE-APACHE-2.0`, No-CLA Inbound = Outbound) |

---

## 3. Architecture & Key Components

### 3-Fabric Apple Silicon Execution Pipeline

```text
[Fabric 1: CPU Real-Time Audio]
  objc2-core-audio AUHAL (local mic -> "Me")
  + Core Audio Process Taps (system/app audio -> "Others", zero Screen Recording TCC)
  -> os_workgroup_join (real-time audio scheduling)
  -> Accelerate vDSP_desamp (hardware-accelerated resampling)
  -> earshot VAD (voice activity detection)
          |
          v  (zero-copy Unified Memory PCM ring)
[Fabric 2: Apple Neural Engine (CoreML cpuAndNeuralEngine)]
  FluidAudio Parakeet TDT 0.6B (primary low-latency ASR)
  + Parakeet 110M CTC spotter (streaming partial hypotheses)
          |
          v  (raw transcript spans; meeting mode persists encrypted directly here)
[Fabric 3: Metal GPU (Dictation Cleanup Only)]
  CleanupBackend trait:
    - MVP:  llama-cpp-2 (Qwen3-0.6B / Qwen3-1.7B + Prompt Lookup Decoding)
    - v1.0: pure-Rust + 11-kernel custom MSL (owo-qwen3-metal)
  -> 7-Layer Anti-Chatbot Guard (guarantees verbatim cleanup, never assistant replies)
  -> Accessibility insertion at cursor (dictation) / encrypted store (meetings)
```

Key architectural components:
1. **Host UI & Input Shell (`OwO Speak.app` — Headless Daemon, Zero Settings Window):**
   - Minimal native AppKit + Metal overlay (`NSPanel` pill styled from `.owo-spec/themes/themes.json` — default `owo_brass` `#101113` anodized surface with Satin Brass `#C8A86B` accent and 120 Hz Metal `o w o` audio-reactive waveform). Zero native settings window and zero menu-bar status item; all configuration opens on demand via `owo ui speak`, and Microphone / Accessibility / System Audio grants follow the [permission-request contract](owo-control.md#permission-request-contract).
   - Dictation trigger: `Fn` hold (push-to-talk) or `Fn` double-tap (hands-free lock), plus native pairing with **OwO Pad**'s unwrapped `KC_RCTL` Talk key.
   - Holds macOS Microphone and Accessibility permissions for cursor insertion; never holds network entitlements.
2. **Sandboxed Zero-Network Core (`owo-core.xpc`):**
   - Separate XPC service (`dev.constdecimalserrno.owo-speak.core`) with `com.apple.security.app-sandbox = true` and **zero network entitlements** (neither `network.client` nor `network.server`), isolating ASR/LLM inference, audio capture DSP, and encrypted transcript storage behind an OS-enforced zero-network sandbox.
   - Full access to CoreML / ANE (`MLComputeUnits.cpuAndNeuralEngine`) and Metal GPU.
3. **Dual-Stream Meeting Capture (Zero Screen Recording / Zero Virtual Drivers):**
   - Uses macOS 15+ **Core Audio Process Taps** (`AudioHardwareCreateProcessTap`) to capture remote call audio (`Others`) alongside AUHAL mic input (`Me`) without requiring Screen Recording TCC or installing third-party virtual audio devices (e.g., BlackHole).
   - Streams `Me` and `Others` independently through Parakeet TDT 0.6B into timestamped, speaker-separated raw transcripts - never generating AI meeting summaries.
4. **Local Dictation Cleanup & 7-Layer Anti-Chatbot Guard:**
   - Runs `Qwen3-0.6B` / `Qwen3-1.7B` on Metal GPU behind a clean `CleanupBackend` trait (MVP backed by `llama-cpp-2` with Prompt Lookup Decoding; v1.0 targeting pure-Rust `owo-qwen3-metal` with 11 custom MSL compute kernels).
   - Applies non-secret `public_glossary` terms from `~/.config/owo/speak.toml` plus decrypted personal vocabulary and snippet expansions loaded strictly in-RAM from AEAD-encrypted `~/Library/Application Support/owo/speak/vault/{dictionary,snippets}.owoe` (zeroized on drop), while enforcing a 7-layer anti-chatbot guard (system framing, token/length caps, refusal/meta-chatter detectors, structural diff bounds, and raw-ASR fallback) so dictation never turns into a chatbot reply.
5. **Isolated Model Fetcher (`owo-fetch`):**
   - Standalone, short-lived binary invoked only when the user explicitly requests a model download.
   - Holds **zero TCC permissions** (no Microphone, no Accessibility, no Contacts/Files access), verifies every downloaded weight archive against committed pinned SHA-256 digests, writes atomically to the model cache, and exits. Supports full **air-gap local import** from an existing folder/USB drive so `OwO Speak` can be provisioned without ever touching the internet.

---

## 4. Apple Silicon M-Series Performance Design

Per [`policies/apple-silicon-performance.md`](../policies/apple-silicon-performance.md):

- **Single Host Target (`aarch64-apple-darwin`, macOS 15/26+):** Compiled with `-C target-cpu=apple-m1`, LTO, `panic = "abort"`, and `--locked`. Zero Intel `x86_64` slices or cross-OS shims.
- **3-Fabric Concurrent Utilization:**
  - **CPU Real-Time Audio:** `objc2-core-audio` AUHAL callbacks join Apple's audio real-time workgroup via `os_workgroup_join` (lock-free ring buffers, zero heap allocations on the audio thread) and use Accelerate `vDSP_desamp` (AMX/NEON hardware-backed resampling) plus lightweight `earshot` VAD.
  - **Apple Neural Engine (ANE):** `FluidAudio` runs Parakeet TDT 0.6B and the 110M CTC spotter via CoreML `cpuAndNeuralEngine` (`FP16`/`INT8`), keeping acoustic inference completely off the Metal GPU queue and preserving battery life during long meetings.
  - **Metal GPU:** Dictation cleanup (`Qwen3-0.6B` / `1.7B`) uses Unified Memory zero-copy buffers (`MTLResourceStorageModeShared`) and Prompt Lookup Decoding (exploiting high token overlap between raw ASR and cleaned text for dramatic speedup). The v1.0 pure-Rust `owo-qwen3-metal` backend (11 custom MSL kernels) is strictly benchmark-gated against `llama-cpp-2` and safe reference checks per `policies/apple-silicon-performance.md` §6.
- **120 Hz ProMotion UI with 0 Hz Idle:** The floating `#101113` `NSPanel` pill renders its `o w o` waveform directly on Metal at 120 Hz while listening, and unmounts/idles at `0 Hz` (`0` GPU wakeups) when dictation is inactive.
- **P-Core vs E-Core Discipline:** Background transcript encryption, indexing, and optional `control.sock` IPC run on `QOS_CLASS_UTILITY` Efficiency cores.

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`CHARTER.md`](../CHARTER.md) Pillar 2 and [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **Zero-Network Core (`owo-core.xpc` & `OwO Speak.app`)** | Silent exfiltration of voice, transcripts, or keystrokes over the network | `owo-core.xpc` runs under macOS App Sandbox (`app-sandbox = true`) with **zero network entitlements**. Neither `OwO Speak.app` nor `owo-core.xpc` links HTTP clients or opens sockets outside local Unix domain IPC. CI audits dependency graphs and entitlements against accidental network regressions. |
| **Isolated Model Fetch (`owo-fetch`)** | Supply-chain tampering or permission creep in a network-capable helper | Runs only on explicit user action, holds **zero TCC permissions** (isolated from mic/accessibility/transcripts), verifies pinned SHA-256 digests before atomic installation, and supports full air-gap local file import. |
| **Encrypt Sensitive Local Data at Rest (`.owoe` Vault)** | Plaintext transcripts, personal dictionary/snippets, or audio exposed to other processes, backups, or disk theft | Personal dictionary (`dictionary.owoe`), snippets (`snippets.owoe`), meeting transcripts (`transcripts/`), and any opt-in retained audio live strictly under `~/Library/Application Support/owo/speak/vault/` encrypted at rest using the versioned **`.owoe`** authenticated envelope (**`AES-256-GCM`** via ARMv8 Crypto extensions, unique per-record CSPRNG nonce, explicit AAD binding version + record ID + metadata). Plaintext `~/.config/owo/speak.toml` holds non-secret settings and optional `public_glossary` only. Keys live exclusively in **macOS Keychain / Secure Enclave** (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, zero iCloud sync, zero plaintext keys on disk), sensitive RAM buffers are zeroized on drop, and Tier-2 uninstall (`--purge-data`) calls `SecItemDelete` on the Keychain key **first** before wiping APFS files. |
| **Zero Default Audio Retention** | Raw meeting audio accumulating on disk | Zero raw meeting audio is written to disk unless the user explicitly opts in - and when opted in, audio is encrypted at rest under the same Keychain/Secure Enclave key and bounded by retention policy. |
| **Least-Privilege TCC** | Over-broad Screen Recording permissions or kernel/HAL driver attack surface | Core Audio Process Taps capture `Others` audio without Screen Recording TCC and without third-party virtual audio drivers. |
| **Local IPC & Mandatory MCP Surface (`control.sock`, `owo_speak_*`)** | Unauthorized cross-UID access or unwanted vault mutations when guardrails are enabled | `OwO Speak` exposes full `owo_speak_*` **100% Agent-User Action Parity (`CHARTER.md` Pillar 5)** over `0600` `AF_UNIX` `owo-ctl/v1` / Service RPC v1 (`~/Library/Application Support/owo/speak/control.sock`, `getpeereid()` + `LOCAL_PEERTOKEN`, via `owo mcp --service speak` with direct `control.sock` fallback when `owod` is absent). Follows the Start-Free Default (`allow`); users may opt into `read-only`, `prompt-user` Micro-Approval Cards, `require_touch_id = true`, or `deny` in `mcp-policy.toml`. Raw audio and Keychain/Secure Enclave vault keys are never exported (Pillar 2). |
| **Anti-Chatbot Cleanup Guard** | Prompt injection in spoken text causing LLM cleanup to emit arbitrary commands or assistant prose | 7-layer anti-chatbot guard bounds output length/edit distance, rejects assistant meta-responses, and fails closed to clean raw ASR text. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 08)

Normative visual design: [Figma Page 08 — OwO Speak](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-9) (`4` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 4-Tab Layout (`Transcript · Overview · Settings · Permissions` — starts on `Transcript`):**
  1. **`Transcript`** *(default landing tab)* — Live dual-stream `Me` / `Others` transcript rendered as **clean, calm transcript lines with no colored left border bars**.
  2. **`Overview`** — Active dictation/meeting engine health, local model status, and vault summary.
  3. **`Settings`** — Dictation hotkey, glossary/snippets, and retention preferences.
  4. **`Permissions`** — Microphone, System Audio, and Accessibility TCC status with 1-click daemon-raised grant requests.

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Mirrors `CHARTER.md`, `policies/`, `products/`, `schemas/`, `tokens/`, `themes/`, `ui-kit/`, and `templates/` into `.owo-spec/` via `scripts/sync-spec.sh`, validates `~/.config/owo/speak.toml` against `schemas/v1/speak.schema.json`, enforces zero drift in CI, and sources the floating pill surface, accent, and 6-state waveform palette from `.owo-spec/themes/themes.json`.
- **With OwO Control & Unified `owo mcp`:** Non-secret `~/.config/owo/speak.toml` settings reload via `owo-config-core` (`< 5 ms` `kqueue`), CLI commands dispatch via `owo speak <action>`, settings open on demand via `owo ui speak` (an `OwO Mux` webview session or loopback browser tab), model installs/air-gap `.owo-pkg` imports route through Zone B2 `libexec/owo-fetch` -> Zone B3 offline verifier, and `owo mcp --service speak` routes `owo_speak_*` under `~/.config/owo/mcp-policy.toml` (Start-Free Default `allow`; opt-in `prompt-user` / `require_touch_id = true`).
- **With OwO Mux (Opt-In Encrypted Transcripts Seam):**
  - `OwO Mux` never reads plaintext transcript or dictionary files from disk (none exist).
  - When the user enables `OwO Speak`'s optional `0600` `~/Library/Application Support/owo/speak/control.sock`, `OwO Mux`'s optional `Transcripts` tab connects as a `getpeereid()`-authenticated local peer to list, search, or copy decrypted `Me` / `Others` transcript snippets into an active coding agent session on demand.
- **With OwO Pad (`OwO-Workshop/owo-hardware`) & OwO Macros (`OwO-Workshop/owo-macros`):**
  - OwO Pad's Key 0 (`KC_RCTL`, unwrapped zero-lag modifier) or `Fn` triggers push-to-talk / hands-free dictation directly with zero dependency on OwO Macros.
  - Optional future status cues can signal OwO Terminal (`thinking`/`working`/`happy` avatar states) strictly via local opt-in USB CDC Wire Protocol v1.
- **With OwO Harness:** Built end-to-end by dogfooding `OwO-Workshop/owo-harness` (`ticket-runbook`, TDD, clean-slate audits, `ADR-0002` privacy gates).

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Cloud transcription, cloud LLM cleanup, iCloud key/transcript sync, or team SaaS dashboards.
- AI-generated meeting summaries or conversational assistant responses inside dictation.
- Screen Recording permissions, third-party virtual audio drivers (BlackHole / Soundflower), or Intel/Linux/Windows builds.
- Writing plaintext meeting transcripts to disk for third-party scraping.

### Open Architecture Decisions
1. **MVP `llama-cpp-2` -> v1.0 `owo-qwen3-metal` Cutover Gate:** Keep both behind `CleanupBackend`; cut over to the 11-kernel pure-Rust MSL implementation once committed Apple Silicon benchmarks prove clear latency/memory wins and equivalence tests pass across `M1`-`M4+` per `policies/apple-silicon-performance.md` §6.
2. **`owo-speak/control.sock` Wire Contract for `OwO Mux` `Transcripts` Tab:** Lock exact JSON-RPC request/response schemas, pagination/size limits, and explicit user opt-in UX between `owo-speak` and `owo-mux` before enabling the Mux tab.
3. **Versioned `.owoe` Envelope Binary Header:** Finalize exact byte offsets of the `owoe-v1` header (magic bytes, format version, algorithm ID `AES-256-GCM`, key ID, 96-bit CSPRNG nonce, AAD binding record ID + schema version + timestamp) so future key rotation and format upgrades remain lossless and fail-closed across transcripts, `dictionary.owoe`, and `snippets.owoe`.
