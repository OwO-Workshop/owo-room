# Product Design Document: OwO Harness & OwO Monitor

**OwO Harness** and **OwO Monitor** form **Layer 0** of **The OwO Line** (`OwO-Workshop/owo-harness`). Every repository in `OwO-Workshop` - including `owo-spec`, `owo-mux`, `owo-hardware`, and `owo-harness` itself - is built by dogfooding OwO Harness.

---

## 1. Product Description

### OwO Harness
An agent-agnostic, pull-only workflow layer that sits on top of any coding agent (Claude Code, Codex, Antigravity, OpenCode, Goose, Cursor, Aider, or plain shell workflows). It ships the master rulebook (`rules/AGENTS.md`), engineering guides (`programming`, `voice`, `extensions`), repeatable skills (`ticket-runbook`, `clean-slate-audit`, `cleanup-comments`, `agent-fuzzing`, `/owo` (`skills/owo/SKILL.md`), `control-panel`, `wipe-agent-context`), and small local tools (`artifact`, `macros`, `ticket-close`, `install-wizard`, `control-panel`, `statusline`) as a `~0.16 MiB` MIT repository cloned to `$OWO_HOME/harness/`.

### OwO Monitor
A fast, single-binary Rust TUI helper (`libexec/owo-monitor`, off `$PATH`, inside `tools/monitor/`, invoked via `owo monitor` or `owo harness <action>`) and matching stdlib Python status-line writer (`tools/statusline/statusline.py`). It displays live CPU (global + per-core), RAM/swap, memory by process, disks, disk usage by project, active coding agent sessions (context usage + current task), per-process network throughput, agent plan usage/pace gauges (`5h` / `7d`), and keeps the Mac awake while running.

### Who It Is For
- Engineers running multiple coding agents across local and remote machines who want repeatable TDD, clean-slate ticket hygiene, audit logs, and zero-lock-in rules that survive switching agent vendors.
- Developers who want one keyboard-first terminal dashboard showing machine load, active agent sessions, and plan burn rate without an Electron app or cloud SaaS.

### What It Is NOT
- **Not a closed framework or SaaS wrapper:** Zero telemetry, zero accounts, zero prompt injection into agent internals, and zero lock-in to any single LLM or agent CLI.
- **Not bundled inside `OwO Mux.app`:** OwO Harness stays standalone Layer 0 so rules and skills iterate in `~0.2 s` (`git pull`) and work in Ghostty, iTerm2, tmux, SSH, or VS Code without requiring a GUI app.
- **Not a secret store:** `$OWO_HOME/harness/` is pull-only public code; machine-local credentials indexes, scoped secret scripts, and personal extensions live beside it in `$OWO_HOME/` outside git.

---

## 2. Canonical Identity

| Surface | OwO Harness | OwO Monitor |
|---|---|---|
| **GitHub Repo** | `OwO-Workshop/owo-harness` | `OwO-Workshop/owo-harness` (`tools/monitor/`) |
| **Replaces / Absorbs** | `const-decimals-harness` | `system-tui` |
| **CLI, MCP & WebView Surface** | CLI: `owo harness <action>` (plus local shell helpers `artifact`, `new-chat`, `new-ticket`, `ticket-close`) · MCP: `owo mcp --service harness` (`owo_harness_*`, 100% Agent-User Action Parity) · WebView: `owo ui harness` · Internal helper (off `$PATH`): `libexec/control-panel` | CLI: `owo monitor` / `owo harness <action>` · Internal TUI helper (off `$PATH`): `libexec/owo-monitor` (telemetry exposed via `owo mcp --service harness` / `owo_harness_*`) |
| **macOS App / Bundle ID** | CLI / browser local page only (no `.app` bundle) | CLI / TUI only (no `.app` bundle) |
| **Root Directory** | `$OWO_HOME` (precedence: `$OWO_HOME` -> `~/.owo` -> `~/context` legacy fallback -> `~/.owo`) | Reads `$OWO_HOME` via identical 4-step precedence |
| **Repo Checkout Path** | `$OWO_HOME/harness/` (pull-only, `RULE-002`) | Built from `$OWO_HOME/harness/tools/monitor/` |
| **Config & Cache Paths** | `$OWO_HOME/machine.env`, `$OWO_HOME/harnesses.md`, `$OWO_HOME/extensions/`, `$OWO_HOME/artifacts/` | `$OWO_HOME/cache/usage.txt` (6-column TSV), `$OWO_HOME/machine.env` |
| **Environment Variables** | `OWO_HOME`, `OWO_DING_SOUND`, `OWO_MACROS_TERMINAL`, `ARTIFACT_OPENER` | `OWO_HOME`, `OWO_PROJECTS_DIR`, `NO_COLOR` |
| **License** | MIT (`templates/LICENSE-MIT`) | MIT (`templates/LICENSE-MIT`) |

---

## 3. Architecture & Key Components

### Part 1: OwO Harness

```text
$OWO_HOME/ (default ~/.owo, mode 0700)
├── harness/             # Pull-only clone of OwO-Workshop/owo-harness (RULE-002)
│   ├── INSTALL.md       # Single-pass 7-harness installer (asks once on step 0)
│   ├── rules/AGENTS.md  # Numbered global rules (RULE-001..RULE-051+)
│   ├── guides/          # programming.md (PROG-*), voice.md (VOICE-*), extensions.md (EXT-*)
│   ├── skills/          # ticket-runbook, clean-slate-audit, cleanup-comments,
│   │                    # agent-fuzzing, control-panel, wipe-agent-context
│   ├── templates/       # Machine-local blanks for credentials/ and extensions/
│   └── tools/           # lib/, install-wizard/, secret-access/, aliases/, macros/,
│                        # statusline/, artifact/, control-panel/, ticket-close/, monitor/
├── extensions/          # Machine-local rules, skills, hooks, voice, aliases (out of git)
├── credentials/         # Machine-local box/service index (out of git)
├── secret-access/       # Scoped secret helper scripts (out of git; RULE-036)
├── audits/              # One markdown audit log per project (RULE-020)
├── artifacts/           # Saved local HTML artifacts, log.tsv, latest.html
├── cache/usage.txt      # Shared 6-column TSV written by statusline.py
├── harnesses.md         # Recorded facts per installed agent harness
└── machine.env          # Machine settings (mode 0600, out of git)
```

Key architectural modules in `OwO-Workshop/owo-harness`:
- **Shared `$OWO_HOME` resolver (`tools/lib/owo-home.sh`):** Single source of truth sourced by every shell tool (`RULE-027`), with matching 4-step logic in Rust (`tools/monitor/`) and Python (`tools/statusline/statusline.py`).
- **Agent-agnostic skill vocabulary (`rules/AGENTS.md`, `INSTALL.md`):** Uses canonical bare `agentskills.io` skill names (`tdd`, `code-review`, `ponytail-review`, `ticket-runbook`, `cleanup-comments`) translated via `$OWO_HOME/harnesses.md` across 7 harnesses (Claude Code, Codex, Antigravity, OpenCode, Goose, Cursor, Aider).
- **13-step Ticket Runbook (`skills/ticket-runbook/SKILL.md`):** Standardizes ticket execution from worktree creation (`RULE-034`), TDD (`RULE-030`), comment cleanup, dual review, CI verification, and automated closing via `tools/ticket-close/ticket-close.sh`.
- **Artifact opener (`tools/artifact/artifact.sh` + `hook.sh`):** Opens local HTML artifacts or links on the user's machine, maintains `$OWO_HOME/artifacts/log.tsv` and `latest.html`, supports remote `artifact pull <host>` (trying `.owo/artifacts/latest.html` first with `context/artifacts/latest.html` legacy fallback), and hooks opportunistically into `OwO Mux` via `owo mux artifact open` / `owo-ctl/v1` IPC.
- **Browser Control Panel (`tools/control-panel/`) & `/owo` OwO Helper Skill (`skills/owo/SKILL.md`):** Zero-external-dependency Rust binary (`~641 KB`, `edition = "2024"`, `unwrap_used = "deny"`, `expect_used = "deny"`) partitioned into `guard.rs` (pure security validator: `127.0.0.1` loopback, `Origin`/`Host` allowlist, 32-hex `X-OwO-Token`, `64 KiB` body / `64` JSON depth caps), `server.rs`, `store.rs`, and `main.rs`. Its `guard.rs` pattern underpins standalone browser fallback for **`owo ui <product>`**, while the **`/owo` OwO Helper skill** bootstraps all installed OwO MCPs and lets any coding agent summon `.owo-spec/ui-kit/` + `.owo-spec/themes/` inspectors and **Micro-Approval Cards** inside `OwO Mux` (`owo-ui://` `AF_UNIX`) or a standalone browser.
- **Macros & Aliases (`tools/macros/`, `tools/aliases/`):** Key-bound `new-ticket.sh` and `new-chat.sh` backed by `macro-helpers.sh` (targeting `owo mux` / `owo-ctl/v1` IPC first when live, then native terminal fallback) plus Bash/Zsh-portable `aliases.sh` (with `aliases.zsh` compatibility wrapper).

### Part 2: OwO Monitor

Built under `tools/monitor/` (Rust, `edition = "2024"`, pinned exact dependencies: `crossterm`, `ratatui`, `sysinfo`) paired with `tools/statusline/statusline.py` (Python 3 standard library only):
- **Panels:** Global + per-core CPU, RAM/swap, top memory processes, mounted disks, project disk usage (configured by `OWO_PROJECTS_DIR` env -> `PROJECT_ROOT` in `machine.env` -> `$HOME/code`, scanning agent-agnostic markers `[".git", "AGENTS.md", "context", "docs"]`), active agent sessions (via `SESSION_LOGS_GLOB` in `machine.env`), per-process network table highlighting AI tools, `AGENT USAGE` (`5h` / `7d` gauges + pace), and clock.
- **Shared usage TSV contract (`$OWO_HOME/cache/usage.txt`):**
  - Single tab-separated line written atomically by `statusline.py`: `epoch\t5h_pct\t5h_reset\t7d_pct\t7d_reset\tpace`.
  - Partial rows render missing fields as `--` instead of discarding valid metrics; entries older than 5 minutes display `(stale)`.
- **Palette contract:** Maps directly to `.owo-spec/themes/themes.json` & `tokens/tokens.json` ANSI codes (`cyan` headers/thinking, `magenta` active AI/idle, `green`/`yellow`/`red` pace and threshold bands, `blue` project bars) and honors `NO_COLOR`.

---

## 4. Apple Silicon M-Series Performance Design

Per [`policies/apple-silicon-performance.md`](../policies/apple-silicon-performance.md):

- **Release builds (`owo-monitor` and `control-panel`):** Target `aarch64-apple-darwin` with `-C target-cpu=apple-m1`, `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`, and `--locked`.
- **Zero-dependency Control Panel:** `tools/control-panel/` links zero external crates (`~641 KB` binary, sub-millisecond startup, negligible RAM).
- **Current `owo-monitor` baseline & Phase 2 native Apple Silicon upgrade:**
  - The absorbed `system-tui` baseline spawns `caffeinate -dimsu -w <pid>`, invokes `nettop -P -L 1` every 2 s, runs `du -sk` on a 30-minute background thread, and invokes `python3` every 15 s to scan session JSONL logs.
  - **Planned native replacement (Phase 2 / Option D):** Replace subprocess polling with direct macOS kernel APIs on Efficiency cores (`QOS_CLASS_UTILITY`) - unprivileged IOKit `IOPMAssertionCreateWithDescription(PreventUserIdleSystemSleep)`, `IOReport` (CPU P/E-cluster, GPU, and ANE residency/watts), Mach `host_statistics64` / `proc_pidinfo`, and a pure-Rust streaming JSONL reader.
  - **Avoid dual keep-awake:** When running inside `OwO Mux` (`TERM_PROGRAM="OwOMux"` and `owo mux keep-alive status` / `owo-ctl/v1` keep-alive active), `libexec/owo-monitor` skips spawning a redundant `caffeinate` child.
- **SIMD / `asm!` stance:** Neither `owo-monitor` nor `control-panel` currently requires hand-written NEON or `asm!`; safe Rust with `apple-m1` auto-vectorization meets interactive TUI frame budgets cleanly. Any future hot-path SIMD kernel must pass all 5 gates in `policies/apple-silicon-performance.md` §6.

---

## 5. Security-to-a-Fault Threat Model & Invariants

Per [`policies/security.md`](../policies/security.md):

| Surface | Threat | Enforced Invariant |
|---|---|---|
| **`$OWO_HOME` & `machine.env`** | Arbitrary shell execution, symlink escape, or multi-user tampering | Create `$OWO_HOME` at `0700` and `machine.env` at `0600`. Refuse symlinked `$OWO_HOME` during wipe/install. Non-shell consumers (`owo-monitor`, `owo-mux`) parse literal `KEY="val"` lines in Rust - never `bash -c "source ..."`. |
| **Secrets (`RULE-036`)** | Agents printing or leaking API keys into transcripts, logs, or caches | Credentials stay outside git in `$OWO_HOME/credentials/` and are reached only through scoped scripts in `$OWO_HOME/secret-access/`. `statusline.py` writes only numeric percentages/resets to `usage.txt` - zero tokens or auth headers. |
| **Control Panel (`tools/control-panel/src/guard.rs`)** | Localhost CSRF, DNS rebinding, oversized JSON DoS | Binds strictly to `127.0.0.1`, validates `Origin` / `Host` against loopback allowlist, enforces per-session token auth, caps JSON nesting depth at `64` and request body size at `64 KiB`, and denies `unwrap_used` / `expect_used` at compile time. |
| **Install & Extensions (`EXT-017`, `EXT-019`)** | Supply-chain compromise from blind `curl \| sh` or unpinned auto-updates | Bans `curl \| sh` and silent auto-updates. Requires inspecting git source and diffs before activating upstream hooks; pins agent/pack versions by default. |
| **Shell Scripts** | Word splitting, flag injection, `/tmp` TOCTOU, Bash 3.2 breakage | Every script uses `set -euo pipefail`, double-quoted variables, `--` before paths, atomic `mktemp` writes inside owned `0700` directories, and macOS `/bin/bash` 3.2 compatibility (`${arr[@]+"${arr[@]}"}`). |
| **Rust Error Safety (`RULE-025`)** | Panics on poisoned locks or malformed files | Zero `.unwrap()` / `.expect()` in production crates; recover poisoned `Mutex` locks via `PoisonError::into_inner`; propagate typed errors with context. |

---

## Embedded UI Contract (`[data-owo-embedded="true"]` · Figma Page 15)

Normative visual design: [Figma Page 15 — OwO Harness](https://www.figma.com/design/vEAXvPK7qIWqYlbe8EB2Zc?node-id=46-16) (`2` frames), [`policies/ui-design-governance.md`](../policies/ui-design-governance.md), and [`design/ui-grid-and-chrome.md`](../design/ui-grid-and-chrome.md).

- **Embedded chrome (`html[data-owo-embedded="true"]`):** Hides `.owo-topbar`, collapses `.owo-sidebar` into a single `32px` inline tab strip (`--owo-subnav-height: 32px`), and inherits host theme CSS variables with zero per-app chrome overrides and zero MCP visual overrides.
- **Locked 2-Tab Layout (`Core Principles & Workflow · Doctor & Setup`):**
  1. **`Core Principles & Workflow`** — Visual learning guide with architecture diagrams (**Plan → Ticket → Parallel Waves**, **4 Test Tiers**, and **Native-First / Walled-Garden**).
  2. **`Doctor & Setup`** — Interactive **8-point Doctor** diagnostics and local `$OWO_HOME` setup health.

---

## 6. Interfaces & Integration Points

- **With OwO Spec:** Mirrors `CHARTER.md`, `policies/`, `products/`, `schemas/`, `tokens/`, `themes/`, `ui-kit/`, and `templates/` into `.owo-spec/` and runs `check-owo-spec.yml` in CI.
- **With OwO Control & Mandatory MCP Surface (`owo_harness_*`, `CHARTER.md` Pillar 5):** Declarative non-secret settings live in `~/.config/owo/harness.toml` (`schemas/v1/harness.schema.json`), edited on demand via `owo ui harness`; CLI commands dispatch via `owo harness <action>` and `owo monitor` (`libexec/owo-monitor` off `$PATH`); shell tools consume `owo config export-env`; `/owo` (`skills/owo/SKILL.md`) bootstraps installed OwO MCPs and launches local WebViews using `.owo-spec/{ui-kit,themes}/`; and `owo_harness_*` (routed via `owo mcp --service harness`, with direct `control.sock` fallback when `owod` is absent) delivers **100% Agent-User Action Parity** across harness rules, skills, audits, artifacts, and `libexec/owo-monitor` telemetry — governed by `~/.config/owo/mcp-policy.toml` (Start-Free Default `allow`, opt-in `read-only` / `prompt-user` / `deny`) while preserving the Pillar 2 `auto_execute_in_zone_b = false` invariant in `harness.schema.json`.
- **With OwO Mux (Option C: Standalone Layer 0 + First-Class Opt-In Bridge):**
  - `tools/macros/macro-helpers.sh`: When `owo` is on `PATH` and `OwO Mux` is live (`owod.sock` or `mux/control.sock`), launches sessions via `owo mux sessions create --cwd <dir> --program <cmd> --arg ...` (`owo-ctl/v1` IPC) before falling back to iTerm2 / Ghostty / Terminal.app.
  - `tools/artifact/artifact.sh`: When `TERM_PROGRAM="OwOMux"` or `OWO_MUX_SOCKET` is live, calls `owo mux artifact open --path <file> --title <title>` (`owo-ctl/v1` IPC, additive to Mux's passive PTY `ArtifactStreamScanner`), falling back cleanly to local browser or remote `artifact pull`.
  - `tools/statusline/statusline.py` -> `$OWO_HOME/cache/usage.txt`: Pure data TSV readable by both `owo-monitor` and `OwO Mux` with zero IPC coupling.
- **With OwO Macros (`OwO-Workshop/owo-macros`):** Any OwO Harness macro (`new-ticket.sh`, `new-chat.sh`) can be bound to an **OwO Pad** or **Wooting UwU** macro key (`F16`-`F18` / `macro_1`–`macro_8`) via **OwO Macros**'s `~/.config/owo/macros.toml` (`[macros.actions]`, migrating `hardware.toml` `[macros]` and `actions.json`).

---

## 7. Non-Goals & Open Architecture Decisions

### Non-Goals
- Embedding `OwO Harness` inside `OwO Mux.app` (rejected: violates `SECURITY.md` zero auto-mutation, breaks Developer ID notarization seal, slows daily dogfooding, and locks out non-Mux terminals).
- Acting as an agent runtime, LLM proxy, or cloud telemetry service.
- Auto-mutating user agent configs silently without an explicit user-confirmed install step.

### Open Architecture Decisions
1. **Shared Apple Silicon Telemetry Crate (Phase 2 / Option D):** Decide when to extract a tiny, zero-subprocess, dual-licensed (`MIT OR Apache-2.0`) `owo-silicon-metrics` crate backed by `IOReport`, IOKit, and Mach so both `owo-monitor` (CLI TUI) and `OwO Mux` (GPUI HUD) share native CPU/GPU/ANE/power metrics without duplicating FFI.
2. **Linux / Remote SSH TUI Scope for `owo-monitor`:** Primary target is Apple Silicon macOS (`aarch64-apple-darwin` per `CHARTER.md` Pillar 3); keep the pure `sysinfo` / `ratatui` core clean while confining `IOReport` / IOKit modules behind `#[cfg(target_os = "macos")]` so lightweight remote-host CLI use does not require macOS frameworks if ever compiled on a remote Linux devbox.
