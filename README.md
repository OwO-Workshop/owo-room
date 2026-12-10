<p align="center">
  <img src=".owo-spec/assets/product-icons/svg/owo-room.svg" alt="OwO Room logo" width="96" height="96">
</p>

# OwO Room (`OwO-Workshop/owo-room`)

Local-first, zero-cloud direct P2P WebRTC voice, video, screen-share, and terminal co-working room daemon in **The OwO Line** (`OwO-Workshop`), built natively for Apple Silicon Macs (`aarch64-apple-darwin`).

See [`.owo-spec/products/owo-room.md`](.owo-spec/products/owo-room.md) for the full binding product design document, security threat model, and 3-surface parity contract (`owo room <action>`, `owo mcp --service room`, `owo ui room`).

## Core Invariants

- **Zero Idle Ports & Zero Cloud Relay:** `libexec/owo-roomd` binds zero listening network sockets when idle (`zero_idle_ports = true`, `zero_cloud_relay = true`). No OwO-hosted signaling, SFU, or TURN servers exist.
- **Fragment-Only Join Links:** Universal join links (`https://owoworkshop.dev/room/<id>#<payload>`) keep the join secret strictly in the URL fragment (`#`).
- **Control-Plane vs. Guest-Plane Separation:** Host controls, settings, and knocking-room approvals live exclusively on `owo ui room`; the ephemeral guest HTTPS/WSS listener serves remote WebRTC SPA, signaling, and approved Phase 3 PTY WSS only.
- **Mandatory Knocking Room & Immediate Kill-Switches:** Guests never auto-enter (`require_knocking_room = true`); kill-switches execute immediately.
- **Visible `OwO Speak` Auto-REC Broadcast:** Local `OwO Speak` recording state broadcasts a mandatory visible `REC` indicator (`require_visible_indicator = true`) to all connected peers.

## Workspace Layout

- `crates/owo-room-core`: Core domain types, fail-closed validators, and architectural invariants.
- `crates/owo-roomd`: Native Apple Silicon daemon binary (`libexec/owo-roomd`, off `$PATH`; zero stray `owo-room` binary).
- Downstream workspace crates added in later waves: `crates/owo-room-server` (`#3`) and `crates/owo-room-ingress` (`#10`).
- `.owo-spec/`: Read-only synced mirror of `OwO-Workshop/owo-spec` (updated via `./scripts/sync-spec.sh`).

## Build & Verify

```sh
./scripts/ci.sh
cargo build --release --locked --bins
target/release/owo-roomd --version
target/release/owo-roomd --help
```

## License & Governance

- Licensed under [Apache-2.0](LICENSE) (No-CLA; see [CONTRIBUTING.md](CONTRIBUTING.md)).
- Vulnerability disclosures: [SECURITY.md](SECURITY.md).
- Trademark guidelines: [TRADEMARK.md](TRADEMARK.md).
