---
status: accepted
---

# Native-First Rule and override vetting gate

OwO Room adopts a **Native-First Rule** across its Rust daemon (`owo-roomd`), core domain crate (`owo-room-core`), ephemeral signaling server (`owo-room-server`), and embedded web clients (`web/call/` and `ui/room/`): platform-native and workspace-shared crates (`owo-ctl`, `tokio`, `.owo-spec/` UI kit) are the default, and bespoke FFI/syscalls, duplicated vendor bundles, or silent error drops are exceptions of last resort.

An audit of `owo-room` v0.1.0 surfaced accumulated debt:
- **65 production `unsafe` tokens** (including raw `kqueue`/signal loops in `config_watch.rs` and `daemon.rs` despite `owo_ctl::DirWatcher` and `tokio` already in `Cargo.toml`, plus duplicated atomic file write helpers in `config.rs` and `approval.rs`).
- **9 silent error drops** (`let _ = ...`) on signaling sends (`signaling.rs`), PTY audit writes (`control_rpc.rs`, `kill_switch.rs`, `pty_bridge.rs`), and approval card persistence (`approval.rs`).
- **1,634 LOC of duplicate vendored CSS** in `web/call/vendor/{owo-ui,themes,tokens}.css` duplicating `ui/room/` and `.owo-spec/`.

This ADR establishes a mandatory vetting gate for every future override and hard, non-increasing CI ratchet ceilings to prevent regressions while existing debt is retired.

## Mandatory Override Vetting Checklist

Every Ticket and PR that adds `unsafe` Rust, raw OS syscalls, vendored UI assets, or error suppression **must** answer these four questions in its plan or PR description before implementation or merge:

1. **Native / shared capability:** Does `owo-ctl`, `tokio`, `std`, or `.owo-spec/` already provide this natively?
2. **Upstream / shared fix:** Can we extend a shared helper or upstream crate instead of duplicating or wrapping it locally?
3. **Fail-closed & single source of truth:** Does this preserve fail-closed error handling (no silent drops) and a single source of truth for UI/theme assets? *(Default decision for silent drops or duplicated assets: **reject**.)*
4. **Live proof:** What automated test (Rust unit/integration, Python bundle check, or Node.js web test) proves it works end to end?

## Hard Ratchet Ceilings

`python3 scripts/check-override-ratchet.py` (backed by `scripts/override-ceiling.json`) enforces three non-increasing ceilings in `scripts/ci.sh` and GitHub Actions CI. Whenever a change reduces a count, the ceiling must be ratcheted down in the same PR:

- **`max_unsafe_prod`:** Non-increasing ceiling on production `unsafe` tokens across `crates/*/src/**/*.rs` (baseline: `65`; Wave 1 target: `<= 35`).
- **`max_silent_drops`:** Non-increasing ceiling on silent error drops (`let _ = ...` on `.try_send(`, `.record(`, `.update_card(`) in production Rust code (baseline: `9`; Wave 2 target: `0`).
- **`max_dup_vendor_css_loc`:** Non-increasing ceiling on duplicated CSS LOC under `web/call/vendor/*.css` (baseline: `1634`; Wave 3 target: `0`).

## Considered Options

- **Advisory review checklist without CI enforcement:** Low friction to adopt, but manual checklists erode quickly under parallel iteration and fail to stop gradual `unsafe`, silent-drop, and asset-duplication creep.
- **Immediate hard ban on all `unsafe`:** Clean in theory, but macOS `O_NOFOLLOW` directory hardening, `pthread_set_qos_class_self_np`, and `libc::fsync` still require audited, minimal `unsafe` blocks behind safe wrappers.

## Consequences

- CI fails closed on any ceiling breach and emits ratchet-down hints when counts drop so technical debt only moves downward.
- Raw `kqueue`/signal loops, silent drops, and duplicate vendored CSS cannot regress once retired across Waves 1–3.
