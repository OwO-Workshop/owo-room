<p align="center">
  <img src=".owo-spec/assets/product-icons/svg/<slug>.svg" alt="OwO <Product> logo" width="96" height="96">
</p>

<h1 align="center">OwO &lt;Product&gt;</h1>

<p align="center">
  Crisp 1-line description of what OwO &lt;Product&gt; does — local-first, native Apple Silicon, zero lock-in.
</p>

<p align="center">
  <strong>Layer &lt;0|1|2&gt;</strong> ·
  <strong>Persona Suite: &lt;OwO Dev | OwO Maker | OwO Hardware&gt;</strong> ·
  <strong>Apple Silicon (<code>aarch64-apple-darwin</code>)</strong> ·
  <strong>&lt;Apache-2.0 | MIT&gt;</strong> ·
  <strong>Zero Telemetry</strong> ·
  <strong>100% FOSS</strong>
</p>

---

<!--
  Canonical Repository README Template for The OwO Line.
  Sync path: .owo-spec/templates/README.md (maintained in OwO-Workshop/owo-spec).
  Rules (Pillar 1 & Pillar 2):
  - Strictly ZERO external image beacons (never use third-party badge hosts or remote <img> tags).
  - Always use the local synced logo at .owo-spec/assets/product-icons/svg/<slug>.svg (width="96" height="96").
  - Keep plain-text inline metadata for Layer, Persona Suite, Apple Silicon (aarch64-apple-darwin), License, Zero Telemetry, and 100% FOSS.
  - Delete this comment block when instantiating in a product repository.
-->

## Overview

Explain in 2–4 direct sentences what **OwO &lt;Product&gt;** does, who it is for, and what it deliberately does *not* do. Name Apple Silicon (`aarch64-apple-darwin`) and local-only constraints plainly.

- **Core capability 1:** Concrete behavior and measurable guarantee.
- **Core capability 2:** Concrete behavior and measurable guarantee.
- **Core capability 3:** Concrete behavior and measurable guarantee.

> Works with any CLI or MCP coding agent - Claude Code, Codex, Antigravity, OpenCode, or your own scripts. Zero prompt injection, zero vendor lock-in.

## Install & Quick Start

Installed à-la-carte from [`OwO-Workshop/homebrew-owo`](https://github.com/OwO-Workshop/homebrew-owo) under the **Mandatory Shared Runtime Core Rule** (`depends_on "owo"` provides the lightweight shared `owo` CLI, `owo ui`, and `owo mcp` control plane with zero forced sibling installs):

```bash
brew tap OwO-Workshop/owo
brew install <formula-or-cask>
```

Quick start:

```bash
# Verify install and local health
<cli> --version

# Open the local WebView or run your first command
owo ui <product>
```

## 3-Surface Interface

Every product in The OwO Line provides 100% agent-user action parity across three local surfaces (`CHARTER.md` Pillar 5):

| Surface | Entry Point | Notes |
|---|---|---|
| **Local WebView** | `owo ui <product>` | On-demand local UI styled by `.owo-spec/ui-kit/` + `.owo-spec/themes/` (ephemeral `127.0.0.1` + 32-hex token or `OwO Mux` `owo-ui://`) |
| **OwO Mux Session** | `OwO Mux --surface <product>` | Opens inside `OwO Mux`'s generic `WKWebView` session over `owo-ui://` -> `0600` `AF_UNIX` (0 TCP ports) |
| **Mandatory MCP** | `owo_<service>_*` (`owo mcp --service <product>`) | Local `0600` `AF_UNIX` Service RPC v1; Start-Free Default (`allow`) with opt-in `mcp-policy.toml` (`read-only`, `prompt-user` 1-click Micro-Approval Cards, `deny`) |

## Configuration & Security

- **Config (non-secret):** `~/.config/owo/<product>.toml` (`0600`, validated against `.owo-spec/schemas/v1/<product>.schema.json`, fail-closed `additionalProperties: false`).
- **Control socket:** `~/Library/Application Support/owo/<product>/control.sock` (`0600` `AF_UNIX`, peer-verified via `getpeereid()` + `LOCAL_PEERTOKEN`).
- **Pillar 2 invariants:** Zero network entitlements on Zone B1 runtime binaries, zero telemetry/analytics/phone-home, no secrets in TOML or environment dumps (sensitive material lives in macOS Keychain `WhenUnlockedThisDeviceOnly` or `.owoe` `AES-256-GCM` vaults), zero shell/`eval` injection, and strict path/symlink validation.

## The OwO Line

Part of **The OwO Line** by [`constdecimalserrno`](https://constdecimalserrno.dev/) (`@const_errno`) — canonical spec and shared assets synced from [`OwO-Workshop/owo-spec`](https://github.com/OwO-Workshop/owo-spec) into `.owo-spec/`.

- **Charter & Policies:** [`.owo-spec/CHARTER.md`](.owo-spec/CHARTER.md) · [`.owo-spec/policies/security.md`](.owo-spec/policies/security.md) · [`.owo-spec/policies/apple-silicon-performance.md`](.owo-spec/policies/apple-silicon-performance.md)
- **Governance:** [LICENSE](LICENSE) · [SECURITY.md](SECURITY.md) · [CONTRIBUTING.md](CONTRIBUTING.md) · [TRADEMARK.md](TRADEMARK.md)

*The OwO Line is an independent open-source developer toolset by `constdecimalserrno` and is not affiliated with OWO / OWO Game (Boreal Technology S.L.) or any third-party AI or hardware vendor.*
