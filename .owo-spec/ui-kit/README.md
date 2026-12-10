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
- `OwOUI.getTheme()` - Returns the normalized active theme preset ID from `document.documentElement.dataset.owoTheme` (defaults to `"owo_brass"`).
- `OwOUI.isEmbedded()` - Returns `true` when `document.documentElement` carries `data-owo-embedded="true"`.
- `OwOUI.syncEmbeddedMode(force?)` - Synchronizes `html[data-owo-embedded="true"]` from an explicit boolean `force`, existing `data-owo-embedded="true"`, `owo-ui://` transport, or `?embedded=1|true`, dispatching `owo:embedded-change` and returning the active boolean state.
- `OwOUI.mountProductBadge({ slug, name, state?, meta?, iconBase?, container? })` - Strict-CSP pure-DOM helper that mounts the canonical `36px` top-right `.owo-product-badge` (`24×24` SVG icon, `Space Grotesk` `700` full product name, optional `11.5px` mono metadata, and optional `8×8` 6-state indicator dot) pinned rightmost inside `.owo-topbar-actions`. Fails closed on unknown/traversal slugs (allowlisted to the 15 canonical slugs in `assets/product-icons/manifest.json`), external/scheme `iconBase` URLs, or bare `"OwO"` / `"owo"` names. Returns `{ element, setState(nextState) }` for live 6-state updates without DOM rebuilds.
- `OwOUI.call(endpoint, body?, options?)` - Validates relative same-origin paths (`/` prefix, rejects `..` and control chars), calls `owo-ui://` directly inside `OwO Mux` or attaches `X-OwO-Token` on `127.0.0.1` loopback, and refuses any non-loopback origin.
- `OwOUI.toast(message, kind?, durationMs?)` - Accessible (`role="status"` / `role="alert"`) toast notification using pure DOM `textContent`, capped at 4 simultaneous toasts (evicting oldest).
- `OwOUI.confirmApproval({ title, badge?, summary?, scope?, diffLines?, danger?, modal?, container? })` - Mounts a machined-metal **Micro-Approval Card** (with `aria-labelledby`, focus restoration on close, and optional `modal: true` `.owo-modal-backdrop` scrim) whenever an action resolves to `prompt-user` under opt-in `mcp-policy.toml`, failing closed to `false` on `Deny` or `Escape`.

## Layout Primitives & Tokens

- **WCAG AA Accent Text:** Use `--owo-accent-text` / `--owo-accent-text-rgb` for links, active borders, and topbar hairlines so contrast stays `>= 4.5:1` across all 9 dark and light presets.
- **Shell & Canvas Variants:** `.owo-shell` (`260px` sidebar, `52px` topbar), `.owo-shell--app` (`100dvh` fixed viewport with independent scrolling panes), `.owo-shell--no-sidebar`, `.owo-main--narrow` (`max-width: 960px`), and `.owo-main--fluid`.
- **Inline Selects & Controls:** All primary controls align to `36px` (`--owo-control-height`). `.owo-select` remains `width: 100%` inside `.owo-field` and switches to `width: auto; max-width: 100%` inside `.owo-topbar-actions`, `.owo-row`, or with `.owo-select--inline`. Use `.owo-textarea--mono` for code/JSON textareas.
- **Split Panes & Inspector Rail:** `.owo-split` (main + `300px` inspector), `.owo-split--equal`, `.owo-split--3col` (responsive stack at `<= 960px`), `.owo-inspector`, `.owo-inspector-section`, and tabular key-value telemetry (`.owo-kv-list`, `.owo-kv-row`, `.owo-kv-key`, `.owo-kv-val`).
- **Embedded Mode (`html[data-owo-embedded="true"]`):** When hosted inside an `OwO Mux` Unified Browser (`WKWebView` over `owo-ui://`), `html[data-owo-embedded="true"]` hides `.owo-topbar`, collapses `.owo-sidebar`, `.owo-subnav`, and `.owo-tabs` into a single `32px` inline sub-nav strip (`--owo-subnav-height: 32px`), and inherits host `--canvas-bg`, `--accent`, and `--accent-border` tokens directly. MCP servers MUST NOT alter layout, chrome, or CSS styling (`policies/ui-design-governance.md`).
- **Empty States, Tables & Banners:** `.owo-empty` / `.owo-empty-title` / `.owo-empty-desc`, `.owo-table-wrap` / `.owo-table` (`>= 11.5px` header cells), and inline status banners (`.owo-banner`, `.owo-banner--ok`, `.owo-banner--warn`, `.owo-banner--error`).
