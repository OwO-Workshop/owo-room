# OwO UI Kit (`.owo-spec/ui-kit/`)

Shared, zero-network local WebView design system for every product and the `/owo` OwO Helper agent skill (`skills/owo/SKILL.md`) in **The OwO Line**.

## Architecture Contract

The OwO Line is headless (zero native settings windows, zero menu-bar status items). Every product's settings and configuration are accessible across three surfaces — **MCP** (`owo_<service>_*`), **standalone WebView** (`owo ui <surface>[/<path>]`), and as an **`OwO Mux` Session** — per the [launcher contract](../products/owo-control.md#3a-owo-ui-launcher-contract-normative). All WebView and Mux Session surfaces share this visual identity (tokens, 9 themes, UI kit) while displaying **each product's own logo** (from `.owo-spec/assets/product-icons/svg/<product>.svg`, cataloged in `.owo-spec/assets/product-icons/manifest.json`) in the surface header and session chrome. Both WebView hosts are served only by `owo-control` (product-private transports are forbidden):

| Host | Transport | Network Ports | Auth |
|---|---|---|---|
| **`OwO Mux.app`** (webview session) | `owo-ui://` custom `WKURLSchemeHandler` -> `0600` `AF_UNIX` | **0 TCP ports** | `getpeereid()` + `LOCAL_PEERTOKEN` |
| **Standalone Browser** (outside `OwO Mux`) | Ephemeral `127.0.0.1` loopback (`ui_guard.rs`, auto-exits on close) | 1 ephemeral loopback port | 32-hex `X-OwO-Token` header + `Origin`/`Host` loopback allowlist |

## Loading Order

Include the synced assets from `.owo-spec/` with relative local URLs only (zero external CDN or font fetches):

```html
<meta name="color-scheme" content="dark">
<meta name="owo-token" content="<!-- injected only on 127.0.0.1 loopback -->">
<link rel="stylesheet" href="./tokens/tokens.css">
<link rel="stylesheet" href="./themes/themes.css">
<link rel="stylesheet" href="./ui-kit/owo-ui.css">
<script src="./ui-kit/owo-ui.js" defer></script>
```

## Mandatory Strict Content-Security-Policy

Every local WebView served by `owo ui <product>` or invoked via `/owo` MUST emit:

```text
default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'
```

- Zero `eval`, zero `new Function`, zero inline scripts/styles, zero `innerHTML` with untrusted text, zero third-party origins.
- Self-hosted OFL-1.1 fonts live in `ui-kit/fonts/` (`sub-SpaceGrotesk-700.woff2` + `sub-JetBrainsMono-400.woff2`, total `< 30 KiB` / `30,720 B`) with verbatim `OFL-SpaceGrotesk.txt` and `OFL-JetBrainsMono.txt`.

## Runtime API (`window.OwOUI`)

- `OwOUI.applyTheme(preset)` - Normalizes any preset alias (`"owo-brass"` -> `"owo_brass"`, `"mono-dark"` -> `"monochrome_dark"`, etc.) and sets `document.documentElement.dataset.owoTheme` in 1 attribute.
- `OwOUI.call(endpoint, body?, options?)` - Validates relative same-origin paths (`/` prefix, rejects `..` and control chars), calls `owo-ui://` directly inside `OwO Mux` or attaches `X-OwO-Token` on `127.0.0.1` loopback, and refuses any non-loopback origin.
- `OwOUI.toast(message, kind?, durationMs?)` - Accessible (`role="status"` / `role="alert"`) toast notification using pure DOM `textContent`.
- `OwOUI.confirmApproval({ title, badge, summary, scope, diffLines, danger, container })` - Mounts a machined-metal **Micro-Approval Card** whenever an action resolves to `prompt-user` under opt-in `mcp-policy.toml` (e.g. policy edits, Touch ID lease, hardware flash, package install, physical print start), failing closed to `false` on `Deny` or `Escape`.
