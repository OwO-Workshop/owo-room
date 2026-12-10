# Native-First Governance & Structural CI Ratchet Policy

Every product in **The OwO Line** (`owo-control`, `owo-mux`, `owo-speak`, `owo-hardware`, `owo-macros`, `owo-maker`, `owo-print`, `owo-engine`, `owo-pixel`, `owo-room`, `owo-harness`) builds on native upstream primitives rather than fragile wrappers, shadowed state, or heuristic magic.

**Core principle:** *Speed and reliability come from simple, composable building blocks — not clever wrappers fighting the platform.*

This policy codifies the seven ecosystem-wide standards established from the `owo-mux` de-bloat (`#612`–`#627`, `#662`) and pairs with the reusable CI ratchet template at `scripts/check-override-ratchet.template.py`.

---

## Standard 1: The Native-First 4-Question Vetting Gate

Mandatory in every OwO repository's `AGENTS.md` (or repo ADR). Before adding any custom wrapper, FFI `unsafe` bypass, OS/runtime swizzle, or heuristic parser on top of a core dependency or OS framework, the ticket or PR **must** answer all four questions:

1. **Does upstream already do this natively?** Audit the linked crate, SDK, or OS framework headers first — you often already pay for the dependency in compile time and binary size.
2. **Can we configure, upgrade, or patch upstream instead of wrapping locally?**
3. **Does this create a second source of truth or a runtime swizzle?** *(Default: reject.)*
4. **What unmocked real-world test proves it works against the live layer it hooks?** *(If you mock the layer you hooked, you did not test the hook.)*

If any answer fails scrutiny, adopt the upstream primitive or fix the boundary directly instead of layering a workaround on top.

---

## Standard 2: Universal Structural CI Ratchets

Every OwO repository runs a fast (`< 15s` on `ubuntu-latest`) structural ratchet check in CI — adapted from `scripts/check-override-ratchet.template.py` + `scripts/override-ceiling.json` — enforcing non-increasing ceilings on:

1. **Max coordinator / root file LOC:** Hard target `< 3,000` LOC for any single coordinator, shell, or daemon file; split by domain when approaching `2,000` LOC.
2. **Runtime swizzles & private SPIs:** Explicit file allowlist plus call-site count ratcheted toward `0`. Test or capture hooks must be quarantined behind `#[cfg(any(test, feature = "test-..."))]` (or Swift `#if DEBUG`) so they never link into shipped binaries.
3. **`unsafe` block / token count per crate or file:** Ratcheted down over time; every `unsafe` requires a `// SAFETY:` invariant plus a benchmark or FFI justification (see `policies/apple-silicon-performance.md` §6).
4. **Raw OS UI / Audio / GPU / Hardware handle allowlist:** Explicit file allowlist for raw handles (`NSWindow`, `NSView`, `CAMetalLayer`, `MTLDevice`, `MTLCommandBuffer`, `objc_msgSend`, CoreAudio raw callbacks, raw WebRTC/USB/`IOHIDManager` handles). Adding a new file to the allowlist requires an accepted ADR.

### Minimal Adoption (`scripts/override-ceiling.json` + CI Job)

Copy `scripts/check-override-ratchet.template.py` from `owo-spec` into `<repo>/scripts/check-override-ratchet.py`, add `<repo>/scripts/override-ceiling.json` pinned to your current baseline:

```json
{
  "scan_dirs": ["crates"],
  "extensions": [".rs"],
  "max_swizzle_calls": 0,
  "swizzle_allowlist": [],
  "unsafe_ceilings": {
    "crates/my-app/src/backend.rs": 0
  },
  "max_file_loc": {
    "crates/my-app/src/coordinator.rs": { "total": 2500, "prod": 2000 }
  },
  "max_any_file_loc": 3000,
  "file_loc_exemptions": [],
  "raw_handle_allowlist": []
}
```

Wire it into GitHub Actions (runs in `< 15s`, zero external dependencies):

```yaml
override-governance:
  name: Structural Override Ratchet
  runs-on: ubuntu-latest
  steps:
    - uses: actions/checkout@v4
    - run: python3 scripts/check-override-ratchet.py
```

Whenever a PR reduces a count below its ceiling or removes the last hit from an allowlisted file, lower the ceiling in `scripts/override-ceiling.json` in the same PR so entropy can only move downward.

---

## Standard 3: Explicit APIs Beat Heuristic Magic

Stop scraping your own UI or guessing user intent. When OwO products need state, names, status, or actions:

- Prefer **explicit user actions**, **structured `owo mcp` tools**, and **structured hooks or protocols** (such as OSC 7501, agent hooks, and `owo-ctl/v1`) over scraping rendered text, snooping stdin, or guessing from hostnames, CWDs, or window titles.
- Whenever you find `> 300` LOC of regexes or English phrase tables reverse-engineering what another app is doing, stop and ask: *"Should this be a 20-line explicit MCP tool or structured hook instead?"*

---

## Standard 4: One Component, One Owner, One Source of Truth

- **Never duplicate a core widget or pipeline behind a boolean flag** (for example, `helper_pane_focused: bool`, `is_secondary_audio`, or `shadow_state`). If two places render a terminal, WebView, waveform, or 3D viewport, extract **one reusable component or entity** that owns its own focus, cache, and lifecycle state.
- **Never keep dead fallback paths alive in production.** When a new bridge or handler replaces an old one, delete the old handler in the same PR. Two active layers handling the same event will drift out of sync.

---

## Standard 5: Bench-Gate Clever Optimizations

Never keep `unsafe` pointer punning, hand-rolled ABI structs, or multi-tier caches "because it feels faster."

- **Rule:** Benchmark the simple, safe upstream path first.
- Keep a complex fast-path **only** if a committed, reproducible benchmark proves the simple path violates a concrete user-visible budget (for example, `8.33 ms` for 120 Hz ProMotion, `16.6 ms` for 60 Hz, or `< 50 ms` audio latency).
- Otherwise, delete the clever code and keep the simple upstream path. (See also `policies/apple-silicon-performance.md` §6 for SIMD / AMX / `asm!` gates.)

---

## Standard 6: Zero Silent Drops & Fail-Closed Diagnostics

- Every rejection, disconnect drop, timeout, or fallback path must either **surface a clear user-facing error** or **emit a structured, grep-able log line** (for example, `dnd.*`, `audio.*`, `rtc.*`, `print.*`).
- Never return `Ok(())` while silently discarding user input or commands on a background worker or IPC channel.
- Never suppress consecutive distinct failures or hide rejections behind empty catch-all branches.

---

## Standard 7: Standard 4-Step Cross-Product Audit & Refactor Template

Before filing de-bloat or simplification tickets for any OwO product (`owo-control`, `owo-speak`, `owo-room`, `owo-print`, `owo-engine`, `owo-pixel`, `owo-hardware`, `owo-mux`), run this 4-step evidence-first audit with zero code changes:

1. **Churn & Bloat Scan (`git log` + `wc -l`):** Identify the top 5 largest files, the top 5 most-patched subsystems (`fix(X)` appearing 4+ times), every `unsafe` block, every OS swizzle or private SPI, and every hardcoded heuristic/scraping table. Check live production logs first to spot silent drop zones.
2. **Upstream Capability Audit:** Inspect every major dependency (`Cargo.toml`, `Package.swift`, `package.json`) for native APIs already linked into the build while the repo hand-rolls worse copies.
3. **Test Blind-Spot Audit:** List every test that mocks the OS, IPC, or hardware layer it claims to verify; plan at least one unmocked headless integration test per critical user flow.
4. **Cut Wave 0–4 Tickets (Zero-Overlap, Dependency-Ordered):**
   - **Wave 0 (Lock the Floor):** Green CI baseline + repo ADR adopting Standard 1 + CI structural ratchet (`scripts/check-override-ratchet.py` + `scripts/override-ceiling.json`).
   - **Wave 1 (Fix Bleeding + Real Test):** Fix top user-facing reliability bugs and add unmocked integration / visual verification tests.
   - **Wave 2 (Unify & Decompose):** Extract unified components (Standard 4) and split any `> 3,000`-LOC coordinator file before upgrading internals.
   - **Wave 3 (Adopt Native Upstream APIs):** Bench-gate every `unsafe` or custom fast-path deletion (Standard 5), then swap hand-rolled code for native upstream APIs.
   - **Wave 4 (Quarantine, Delete Bloat & Lower Ceilings):** Quarantine test/debug hooks behind test features, delete low-value heuristics, and ratchet `scripts/override-ceiling.json` down to the new floor.
