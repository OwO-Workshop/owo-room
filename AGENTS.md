# OwO Room (`OwO-Workshop/owo-room`) — Agent Rules

Part of **The OwO Line** (`OwO-Workshop`). The master charter, policies, product design docs, schemas, themes, and UI kit synced into `.owo-spec/` (`CHARTER.md`, `policies/security.md`, `policies/apple-silicon-performance.md`, `products/owo-room.md`, `schemas/v1/room.schema.json`, `schemas/v1/mcp-policy.schema.json`, `themes/`, `ui-kit/`) are binding — never hand-edit `.owo-spec/`.

## Non-Negotiable Core Pillars

1. **100% Free & Open Source Forever (`Apache-2.0`, No-CLA):** Zero telemetry, zero analytics, zero OwO cloud signaling/relay, zero phone-home.
2. **Security-Focused to a Fault (Fail Closed):**
   - **Zero Idle Ports & Zero Cloud Relay:** `ZERO_IDLE_PORTS = true` and `ZERO_CLOUD_RELAY = true` are hard `const` invariants. `libexec/owo-roomd` binds zero TCP/UDP/HTTPS/WSS ports when no session is active, and tears down its ephemeral guest listener immediately on `owo_room_stop` or `idle_shutdown_secs`.
   - **Fragment-Only `#<payload>` Join Links & Fail-Closed Deep Links:** Universal join links (`https://owoworkshop.dev/room/<id>#<payload>`) keep the join secret strictly in the URL fragment (`#`). `owo://room/join` always opens a fail-closed Join confirmation sheet and never auto-joins silently.
   - **Strict Control-Plane vs. Guest-Plane Separation:** Local host settings, knocking-room approvals, and Micro-Approval Cards run exclusively on `owo ui room` (`owo-ui://` `0600` `AF_UNIX` or ephemeral `127.0.0.1` + `X-OwO-Token`, `connect-src 'self'`). `owo-roomd`'s ephemeral guest HTTPS/WSS plane serves remote WebRTC SPA, room signaling, and Phase 3 approved PTY WSS only.
   - **Mandatory Knocking Room & Immediate Kill-Switches:** `REQUIRE_KNOCKING_ROOM = true`; guests never auto-enter. Kill-switches (`stop`, `kick_peer`, `reject_knock`, `revoke_terminal_share`, `mute_local`) execute immediately.
   - **Keychain-Only BYO TURN & Zero Secrets in TOML:** `~/.config/owo/room.toml` (`0600`, validated against `.owo-spec/schemas/v1/room.schema.json`) holds non-secret config only. Optional BYO TURN credentials live strictly in macOS Keychain (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`), zeroized in RAM on drop.
   - **Visible `OwO Speak` Auto-REC Broadcast & Opt-In Phase 3 Co-Working:** `REQUIRE_VISIBLE_REC_INDICATOR = true` and `ALLOW_UNAPPROVED_REMOTE_INPUT = false` are hard `const` invariants.
   - **Zero `.unwrap()`, `.expect()`, or `panic!()`:** Enforced across all workspace and test targets via `[workspace.lints.clippy]`. Every `unsafe` block must document its invariants in a `// SAFETY:` block.
   - **`ADR-0002` privacy gate:** Strictly `constdecimalserrno` / `OwO-Workshop` identity; zero absolute local paths, CGNAT IPs, personal emails, or secret prefixes in tracked files.
3. **Apple Silicon M-Series Macs Only (`aarch64-apple-darwin`) + Max Performance:** Native `arm64` Rust (`edition = "2024"`, `-C target-cpu=apple-m1`, `lto = "thin"`, `panic = "abort"`, `strip = "symbols"`), `libexec/owo-roomd` off `$PATH` (zero stray `owo-room` binary).

## Workspace Components

- `crates/owo-room-core`: Core domain types, fail-closed validators, and binding architectural invariants.
- `crates/owo-roomd`: Native `arm64` daemon binary (`libexec/owo-roomd`, off `$PATH`; `--version`, `--help`).
- **Planned workspace additions:** `#3` adds `crates/owo-room-server` and `#10` adds `crates/owo-room-ingress` to root `Cargo.toml` (`[workspace].members`) and `scripts/ci.sh` (`cargo fmt -p ...`).
- `.owo-spec/`: Read-only synced mirror of `OwO-Workshop/owo-spec`, updated via `./scripts/sync-spec.sh` and verified in CI (`check-owo-spec.yml`).

## Verification Commands

- `cargo fmt -p owo-room-core -p owo-roomd -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace --locked`
- `cargo deny check`
- `./scripts/ci.sh`
- `./scripts/sync-spec.sh --check`

## Ticket runbook

- **Merge level:** Free rein (`OwO-Workshop/*`, per `RULE-013`)
- **Deploy method:** Homebrew release tag / no deploy on merge
- **Merge deploys:** no
- **Autonomous deploy:** no
- **Deploy window / freeze:** none
- **Shared / critical-path code:** `Cargo.toml`, `deny.toml`, `scripts/ci.sh`, `scripts/sync-spec.sh`, `.github/workflows/`, `crates/owo-room-core/src/`, `crates/owo-roomd/src/`
- **Confirmed expected outages:** none
