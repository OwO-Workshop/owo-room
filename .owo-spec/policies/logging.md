# Standardized Structured Logging Policy

Every product, daemon, CLI, and local WebView in **The OwO Line** emits structured, machine-parseable, privacy-safe logs to a single canonical local sink controlled by **OwO Control**.

**Core principle:** *Logs must make bugs trivial to diagnose without ever leaking user content, secrets, or personal data (`ADR-0002`).*

This policy pairs with [policies/security.md](security.md) (fail-closed `0700`/`0600` permissions and `ADR-0002` privacy), [policies/native-first-governance.md](native-first-governance.md) (Standard 6: Zero Silent Drops & Fail-Closed Diagnostics), and [schemas/v1/owo.schema.json](../schemas/v1/owo.schema.json) (`[logging]`).

---

## 1. Canonical Log Levels

All OwO services share one ordered set of six canonical levels:

| Level | When to Emit | Default in Production |
|---|---|---|
| `trace` | High-frequency internal state transitions, frame/event loop steps, and fine-grained structural input diagnostics during active development. | Off |
| `debug` | Subsystem decisions, IPC routing, focus/IME structural transitions, config reload diffs, and non-fatal retry paths during active development. | Off |
| `info` | Lifecycle milestones (startup, shutdown, hot reload, peer connect/disconnect, job start/complete). | **Default** |
| `warn` | Recoverable anomalies, degraded fallbacks, rejected untrusted inputs, and approaching resource limits. | On |
| `error` | Operation failures, I/O errors, invariant violations, and fail-closed security rejections. | On |
| `off` | Disables log emission for the targeted service (or globally when set as the top-level level). | Off |

- **Default level:** `info` across all products.
- **Active development override:** Operators and coding agents may raise the global level or a single service's level to `debug` or `trace` without restarting running daemons.

---

## 2. Centralized Control in OwO Control & Hot Reload

Logging configuration lives in the shared non-secret hub config at `~/.config/owo/owo.toml` (`0700` dir, `0600` file), validated against `schemas/v1/owo.schema.json` under `[logging]`:

```toml
schema_version = 1

[logging]
level = "info"
max_file_mb = 10
max_rotated_files = 5

[logging.services]
mux = "debug"
owod = "info"
speak = "warn"
```

### 2.1 Configuration Keys

| Key | Type | Default | Constraints | Purpose |
|---|---|---|---|---|
| `logging.level` | `string` | `"info"` | `trace \| debug \| info \| warn \| error \| off` | Global default level for every OwO service. |
| `logging.services.<id>` | `string` | *(unset)* | Key matches `^[a-z0-9][a-z0-9_-]{0,31}$`; value is a canonical level | Per-service level override (for example `mux`, `control`, `owod`, `speak`, `macros`, `print`, `maker`, `hardware`, `engine`, `pixel`, `room`, `harness`). |
| `logging.max_file_mb` | `integer` | `10` | `1..=256` | Max size in MiB of each active `<service>.jsonl` file before rotation. |
| `logging.max_rotated_files` | `integer` | `5` | `1..=32` | Number of rotated historical files retained per service. |

### 2.2 CLI Control & Live Hot Reload

- **One-CLI control:** Set or inspect logging levels via `owo config`:
  ```bash
  owo config set logging.level debug
  owo config set logging.services.mux trace
  owo config get logging
  ```
- **Hub fan-out (`owod`):** Updating `~/.config/owo/owo.toml` triggers `owod`'s `kqueue` (`EVFILT_VNODE`) watcher, which fans out `config.changed` (and `state.publish` updates for subscribed peers) over `owod.sock` so every connected daemon and app updates its active log filter in `< 5 ms` with zero restart.
- **Standalone hot reload:** When `owod` is not running (Pillar 1 standalone-first), products using `owo-config-core` watch `~/.config/owo/owo.toml` directly via `kqueue` and apply `[logging]` changes live.
- **Local environment override (`OWO_LOG`):** For ad-hoc local debugging or tests, processes honor `OWO_LOG` with either a single level (`OWO_LOG=debug`) or comma-separated `<service>=<level>` directives (`OWO_LOG=mux=trace,owod=debug`).
- **Resolution precedence (highest wins):**
  1. Process `OWO_LOG` environment variable (local debug override)
  2. `logging.services.<service_id>` in `~/.config/owo/owo.toml`
  3. `logging.level` in `~/.config/owo/owo.toml`
  4. Built-in default (`info`)

> **Invariant:** Raising the log level via `owo.toml` or `OWO_LOG` **never** relaxes `ADR-0002` redaction rules (§4).

---

## 3. Canonical Sink, Permissions, Rotation & JSONL Record Format

### 3.1 File Layout & Permissions

- **Directory:** `~/Library/Logs/OwO/` — created with mode `0700`, owned by `geteuid()`, non-symlink (`O_NOFOLLOW`). Fail closed (refuse to write to the directory and emit a single warning to `stderr`) if an existing directory is a symlink or group/world-writable (`mode & 0o022 != 0`).
- **Per-service file:** `~/Library/Logs/OwO/<service>.jsonl` — created under `umask(0o077)` with mode `0600` (`O_NOFOLLOW`), where `<service>` is the canonical service ID (`^[a-z0-9][a-z0-9_-]{0,31}$`).
- **Size-based rotation:** When `<service>.jsonl` reaches `max_file_mb` MiB, rotate atomically in place (`<service>.jsonl` -> `<service>.jsonl.1` -> ... -> `<service>.jsonl.<N>`), deleting files older than `max_rotated_files`. All rotated files MUST retain mode `0600`.

### 3.2 JSONL Record Schema

Every log entry is a single UTF-8 JSON object terminated by `\n` (one record per line; no multi-line pretty-printing):

```json
{"ts":"2026-12-10T17:00:00.123Z","level":"debug","service":"mux","target":"mux::input::ime","event":"input.key_drop","session_id":"sess_01","fields":{"focused_pane":"pane_2","key_kind":"printable","ime_composing":true,"handled":false,"drop_reason":"ime_preedit_active"}}
```

| Field | Required | Type | Specification |
|---|---|---|---|
| `ts` | Yes | `string` | UTC RFC 3339 timestamp with millisecond or microsecond precision (`YYYY-MM-DDTHH:MM:SS.sssZ`). |
| `level` | Yes | `string` | Lowercase canonical level (`trace`, `debug`, `info`, `warn`, `error`). |
| `service` | Yes | `string` | Canonical OwO service ID (`^[a-z0-9][a-z0-9_-]{0,31}$`). |
| `target` | Yes | `string` | Subsystem or module path (for example `mux::input::ime`, `owod::router`, `speak::audio`). |
| `event` | Yes | `string` | Stable, grep-able dot-delimited event slug (for example `config.reloaded`, `ipc.peer_rejected`, `input.key_drop`) per `policies/native-first-governance.md` Standard 6. |
| `session_id` | No | `string` | Optional correlation ID for a terminal, room, dictation, or WebView session. |
| `request_id` | No | `string` | Optional correlation ID for a CLI, RPC (`owo-ctl/v1`), or MCP tool invocation. |
| `fields` | Yes | `object` | Structured key-value metadata (`{}` when empty). Strictly redacted per §4. |

---

## 4. Strict `ADR-0002` Privacy Redaction (Non-Negotiable)

Every OwO logger MUST enforce `ADR-0002` privacy boundaries at **all** log levels (`error` through `trace`).

### 4.1 Strictly Forbidden Content

Never write any of the following to any log sink, `os.log` stream, or `stderr` diagnostic:

1. **Secrets & credentials:** API keys, OAuth/session tokens, `X-OwO-Token` headers, `OwO Print` Access Codes, `OwO Room` BYO TURN credentials or `#<payload>` join fragments, Keychain items, private keys, or `Authorization` headers.
2. **Clipboard contents:** Any text, image, or payload read from or written to `NSPasteboard` / clipboard buffers.
3. **Dictation & vault data (`OwO Speak`):** Raw PCM audio, decrypted transcripts, personal dictionary entries, or snippets (`.owoe` vault contents).
4. **Raw user input & PTY text:** Raw typed characters, keystroke strings, password prompts, terminal scrollback, or stdin/stdout user payloads.

### 4.2 Structural-Only Keyboard, Focus & IME Diagnostics

When debugging input, focus, or IME behavior at `debug` or `trace`, emit **structural metadata only** — never the character, string, or keystroke text:

- Allowed structural fields: `focused_pane`, `key_kind` (coarse enum such as `"printable"`, `"control"`, `"navigation"`, `"modifier"`, `"ime_commit"`), `ime_composing` (`bool`), `handled` (`bool`), `drop_reason` (stable reason slug such as `"ime_preedit_active"`, `"modal_capture"`, `"pane_unfocused"`).
- Forbidden fields: raw character values, Unicode scalars, NSEvent `characters` / `charactersIgnoringModifiers`, marked/preedit text strings, or pasted strings.

### 4.3 Defense-in-Depth Redaction Filter

Every logger implementation SHOULD apply a boundary redaction pass before serialization that replaces values for sensitive field keys (`token`, `secret`, `password`, `credential`, `authorization`, `api_key`, `access_code`, `clipboard`, `transcript`, `raw_text`, `characters`) with `"[REDACTED]"`.

---

## 5. Cross-Language Product Adoption Contract

### 5.1 Rust (`owo-control`, `owod`, `owo-mux`, `owo-speak`, `owo-print`, `owo-maker`, `owo-engine`, `owo-pixel`, `owo-room`, `owo-monitor`)

- **Shared zero-dependency logger (`owo_ctl::logging`):** All Rust products already link `crates/owo-ctl` and SHOULD use `owo_ctl::logging` (`OwoLogger`, `LogLevel`, `LoggerConfig`, `LogContext`) directly — zero new external crates, lock-free `AtomicU8` level filtering, built-in `OWO_LOG` override, `0700`/`0600` `O_NOFOLLOW` size-based rotation, and `ADR-0002` redaction. Products that also use `tracing` may bridge into the same `~/Library/Logs/OwO/<service>.jsonl` sink with a reloadable filter handle.
- **Hot reload:** Wire `owo-config-core` (`kqueue`) and `owod` `config.changed` / `state.publish` notifications into `OwoLogger::set_level()` so level updates apply live in `< 5 ms`.
- **Fail-safe I/O (`RULE-025`):** Never `.unwrap()` or `.expect()` on log directory creation, file rotation, or JSON serialization. If the log sink fails a permission check or runs out of disk space, emit a single warning to `stderr` and keep the service running.

### 5.2 Swift (`OwO Macros`, `OwO Speak` Metal Pill)

- **Dual local sink:** Emit Apple unified logs via `os.Logger` (marking any non-structural metadata `privacy: .private`) **and** append matching structured JSONL records to `~/Library/Logs/OwO/<service>.jsonl` (`0700`/`0600` with size-based rotation).
- **Hot reload:** Subscribe to `[logging]` updates from `libowo_config.a` (`owo-config-core`) or `owod` `config.changed` so the active minimum level updates without restarting the app or daemon.
- **Safety:** Zero force unwraps (`!`) or `try!` on log file handles or JSON encoding.

### 5.3 JS/TS WebViews (`owo ui <surface>`, `ui-kit`)

- **Zero-network CSP:** Local WebViews run under strict `connect-src 'self'` (zero external telemetry or remote log shipping).
- **Host-bridged sink:** Structured client diagnostic events (`level`, `target`, `event`, optional `request_id`, redacted `fields`) are forwarded over the existing `owo-ui://` or authenticated loopback (`X-OwO-Token`) bridge so the owning `owo-control` / `OwO Mux` host enforces the active `[logging]` level and appends them to the `0600` JSONL sink.
- **Redaction:** Never log form secret values, `X-OwO-Token` headers, or URL `#<payload>` fragments in WebView `console.*` or bridged log payloads.
